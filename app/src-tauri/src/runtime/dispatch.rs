// Ported from desktop/src-tauri/src/dispatch.rs @ 1b877a8
//
// Job dispatch — orchestration for single job execution.
//
// Flow:
//   1. JobStore.insert(Queued) + emit event
//   2. Spawn background task
//   3. Acquire per-issue lock → acquire the work-tree lock → acquire global semaphore permit
//   4. Transition to Running + emit
//   5. Prepare per-job log directory + start progress channel
//   6. transport.run() — cancellable; detach and keep waiting on soft timeout expiry
//   7. Transition to Succeeded or Failed + attach output + emit
//
// Sequential child execution for parent issues is handled by the caller receiving events and
// calling `dispatch` sequentially (the runtime exposes only a single-job primitive).
//
// Changes from the original:
//   - `AppHandle` → `Arc<dyn RuntimeContext>`, which is also what the spawned task holds.
//   - `servers::emit_to_server(app, server, EVENT_JOB_*, payload)` → `ctx.emit(scope, …)`. Both
//     names are unchanged. `agent://job/stream` is `Conversation`-scoped on the job id: a job is
//     a conversation as far as the event log is concerned, and the stream is many events per job
//     that only that job's subscriber wants. `agent://job/update` is the same scope, so a
//     subscriber following one job gets its transitions and its output on the one filter.
//   - D8: `server: Option<String>` → a required `deployment_id`, so `emit_update` no longer has
//     a "job that belongs to nobody" case to skip.
//   - The work-tree lock is new, and is the other half of the `issue_lock` split RLY-1-5 made:
//     the issue lock is per server, the work tree is not. Two servers whose project mappings
//     point at the same checkout have to serialise there (design §2.1, last bullet).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::config;
use super::context::EventScope;
use super::jobs::{self, ChatMessage, Job, JobStore, EVENT_JOB_STREAM, EVENT_JOB_UPDATE};
use super::runners::{self, Runner};
use super::transports::{self, LogPaths, RunProgress};
use super::SharedRuntime;

/// Payload of `agent://job/stream` — incremental stdout of a running job.
#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct JobStreamEvent {
    job_id: String,
    chunk: String,
    /// The server this job belongs to. The event is already addressed to that server's
    /// subscribers; this lets the page check for itself, since a JS `listen()` registers with the
    /// `Any` target. Same arrangement as every session event.
    server: String,
}

pub struct DispatchInput {
    pub issue_code: String,
    pub mode: jobs::JobMode,
    pub runner_id: String,
    pub model: String,
    pub prompt: String,
    pub cwd: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub previous_session_id: Option<String>,
    /// The deployment server this job belongs to (D8). Required — see [`jobs::Job`].
    pub deployment_id: String,
    /// The workspace `cwd` was resolved from, when the caller had one (RLY-3-4). Recorded on the
    /// job so `job.list` can name the checkout without naming the directory.
    pub workspace_id: Option<String>,
}

/// The scope every event about one job goes out on.
fn job_scope(job: &Job) -> EventScope {
    EventScope::Conversation {
        deployment_id: job.deployment_id.clone(),
        conversation_id: job.id.clone(),
    }
}

pub async fn dispatch(
    ctx: &SharedRuntime,
    store: &JobStore,
    input: DispatchInput,
) -> Result<Job, String> {
    if store
        .has_active_for(&input.issue_code, &input.deployment_id)
        .await
    {
        return Err(format!(
            "이슈 {}에 이미 진행 중인 작업이 있습니다",
            input.issue_code
        ));
    }

    // look up runner (snapshot at dispatch time since it may change)
    let all = runners::load(ctx.as_ref()).await?;
    let runner = all
        .into_iter()
        .find(|r| r.id() == input.runner_id)
        .ok_or_else(|| format!("runner not found: {}", input.runner_id))?;

    let mut job = Job::new(
        input.deployment_id.clone(),
        input.issue_code.clone(),
        input.mode,
        input.runner_id.clone(),
        input.model.clone(),
    );
    // Appending the user message to the accumulated conversation immediately on dispatch
    // lets the caller's chat view show the sent prompt even while the job is running.
    let mut initial_messages = input.messages.clone();
    initial_messages.push(ChatMessage {
        role: "user".into(),
        content: input.prompt.clone(),
    });
    job.messages = initial_messages;
    job.workspace_id = input.workspace_id.clone();
    store.insert(job.clone()).await;
    emit_update(ctx.as_ref(), &job);

    let ctx2 = Arc::clone(ctx);
    let store2 = store.clone();
    let job_id = job.id.clone();
    let deployment_id = input.deployment_id;
    let prompt = input.prompt;
    let cwd = input.cwd;
    let model = input.model;
    let issue_code = input.issue_code;
    let prior_messages = input.messages;
    let previous_session_id = input.previous_session_id;

    tokio::spawn(async move {
        run_with_locks(
            ctx2,
            store2,
            deployment_id,
            job_id,
            runner,
            model,
            prompt,
            cwd,
            issue_code,
            prior_messages,
            previous_session_id,
        )
        .await;
    });

    Ok(job)
}

#[allow(clippy::too_many_arguments)]
async fn run_with_locks(
    ctx: SharedRuntime,
    store: JobStore,
    deployment_id: String,
    job_id: String,
    runner: Runner,
    model: String,
    prompt: String,
    cwd: Option<String>,
    issue_code: String,
    prior_messages: Vec<ChatMessage>,
    previous_session_id: Option<String>,
) {
    // per-issue lock, per server — the same prefix on two backends is two different issues
    let lock = store.issue_lock(&deployment_id, &issue_code).await;
    let _guard = lock.lock().await;

    // …and the work tree, which is *not* per server. Two deployments' project mappings can point
    // at the same checkout, and then the same folder is being written to twice (design §2.1).
    // Taken after the issue lock and always in that order, so two jobs cannot each hold one.
    let _worktree_guard = match cwd.as_deref() {
        Some(path) => {
            let lock = store.worktree_lock(std::path::Path::new(path)).await;
            Some(lock.lock_owned().await)
        }
        None => None,
    };

    // global semaphore
    let sem = store.semaphore();
    let _permit = match sem.acquire_owned().await {
        Ok(p) => p,
        Err(e) => {
            finalize_failure(ctx.as_ref(), &store, &job_id, format!("semaphore: {e}")).await;
            return;
        }
    };

    // cancel flag + transition to Running
    let cancel_flag = match store.cancel_flag(&job_id).await {
        Some(f) => f,
        None => {
            finalize_failure(
                ctx.as_ref(),
                &store,
                &job_id,
                "cancel flag missing".to_string(),
            )
            .await;
            return;
        }
    };
    if cancel_flag.load(Ordering::SeqCst) {
        finalize_cancelled(ctx.as_ref(), &store, &job_id).await;
        return;
    }
    if let Some(j) = store.update(&job_id, jobs::mark_started).await {
        emit_update(ctx.as_ref(), &j);
    }

    // log directory + file paths (only actually used by CLI transport)
    let log_dir = match config::job_dir(ctx.as_ref(), &deployment_id, &job_id) {
        Ok(d) => d,
        Err(e) => {
            finalize_failure(ctx.as_ref(), &store, &job_id, format!("job_dir: {e}")).await;
            return;
        }
    };
    // Housekeeping at the one moment a new directory is created, so the count cannot climb.
    // Live jobs are named so a detached one that has gone quiet is not swept out from under
    // whoever is still tailing it.
    config::prune_job_logs(ctx.as_ref(), &deployment_id, &store.live_ids().await).await;
    let stdout_path = log_dir.join("stdout.log");
    let stderr_path = log_dir.join("stderr.log");
    let log_paths = LogPaths {
        stdout: stdout_path.clone(),
        stderr: stderr_path.clone(),
    };
    // For CLI jobs, write log paths upfront so the caller can know them before execution starts.
    if matches!(runner, Runner::Cli(_)) {
        if let Some(j) = store
            .update(&job_id, |j| {
                j.stdout_log = Some(stdout_path.to_string_lossy().into_owned());
                j.stderr_log = Some(stderr_path.to_string_lossy().into_owned());
            })
            .await
        {
            emit_update(ctx.as_ref(), &j);
        }
    }

    // progress channel — receives Started/Detached events sent by the transport,
    // applies them to the store, and emits them.
    let (prog_tx, mut prog_rx) = tokio::sync::mpsc::unbounded_channel::<RunProgress>();
    let ctx_p = Arc::clone(&ctx);
    let store_p = store.clone();
    let job_id_p = job_id.clone();
    let deployment_p = deployment_id.clone();
    let progress_task = tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            match ev {
                RunProgress::Started { pid } => {
                    if let Some(j) = store_p
                        .update(&job_id_p, |j| {
                            j.pid = Some(pid);
                        })
                        .await
                    {
                        emit_update(ctx_p.as_ref(), &j);
                    }
                }
                RunProgress::Detached => {
                    if let Some(j) = store_p.update(&job_id_p, jobs::mark_detached).await {
                        emit_update(ctx_p.as_ref(), &j);
                    }
                }
                RunProgress::Chunk { text } => {
                    // Not written to the store — the full output is already on disk and
                    // readable via the job log reader. Keeping chunks out of the Job keeps the
                    // per-transition update events small.
                    let payload = JobStreamEvent {
                        job_id: job_id_p.clone(),
                        chunk: text,
                        server: deployment_p.clone(),
                    };
                    if let Ok(v) = serde_json::to_value(payload) {
                        ctx_p.emit(
                            EventScope::Conversation {
                                deployment_id: deployment_p.clone(),
                                conversation_id: job_id_p.clone(),
                            },
                            EVENT_JOB_STREAM,
                            v,
                        );
                    }
                }
            }
        }
    });

    // Execute — when transport::run returns, prog_tx is dropped and progress_task terminates.
    let result = transports::run(
        &runner,
        &model,
        &prompt,
        cwd.as_deref(),
        cancel_flag.clone(),
        &prior_messages,
        previous_session_id.as_deref(),
        log_paths,
        prog_tx,
    )
    .await;
    let _ = progress_task.await;

    match result {
        // An empty answer is a failed job (RLY-5-114). agy on issue work was refused a file read
        // headless, exited 0 with `response: ""`, and the job was marked done — the dialog showed an
        // empty ASSISTANT bubble and nothing else. The reason was on stderr the whole time.
        Ok(run_result) if run_result.text.trim().is_empty() => {
            let reason = if matches!(runner, Runner::Cli(_)) {
                transports::no_answer_reason(&stderr_path)
            } else {
                "러너가 답 없이 끝났습니다.".to_string()
            };
            finalize_failure(ctx.as_ref(), &store, &job_id, reason).await;
        }
        Ok(run_result) => {
            let output = run_result.text;
            let new_session_id = run_result.session_id.or(previous_session_id);
            // Accumulated conversation: (prior + user) is already in job.messages at start time.
            // Here we only append the assistant reply. The detached flag is also cleared at finalize.
            if let Some(j) = store
                .update(&job_id, |j| {
                    jobs::mark_succeeded(j, output.clone());
                    j.messages.push(ChatMessage {
                        role: "assistant".into(),
                        content: output,
                    });
                    j.session_id = new_session_id;
                    j.detached = false;
                })
                .await
            {
                emit_update(ctx.as_ref(), &j);
            }
        }
        Err(e) if e == "취소됨" => {
            finalize_cancelled(ctx.as_ref(), &store, &job_id).await;
        }
        Err(e) => {
            finalize_failure(ctx.as_ref(), &store, &job_id, e).await;
        }
    }
}

async fn finalize_failure(
    ctx: &dyn super::RuntimeContext,
    store: &JobStore,
    job_id: &str,
    error: String,
) {
    if let Some(j) = store
        .update(job_id, |j| {
            jobs::mark_failed(j, error);
            j.detached = false;
        })
        .await
    {
        emit_update(ctx, &j);
    }
}

async fn finalize_cancelled(ctx: &dyn super::RuntimeContext, store: &JobStore, job_id: &str) {
    if let Some(j) = store
        .update(job_id, |j| {
            jobs::mark_cancelled(j);
            j.detached = false;
        })
        .await
    {
        emit_update(ctx, &j);
    }
}

/// Job state changes go to the subscribers of that job, on that job's server.
///
/// The desktop version had to skip jobs with no origin — records written before the field
/// existed. D8 makes `deployment_id` required, so there is no such case left.
fn emit_update(ctx: &dyn super::RuntimeContext, job: &Job) {
    match serde_json::to_value(job) {
        Ok(v) => ctx.emit(job_scope(job), EVENT_JOB_UPDATE, v),
        Err(e) => eprintln!("작업 이벤트를 만들 수 없습니다: {e}"),
    }
}

// ---------- Entry points ----------

/// Stops a job of that server. `commands.rs::cancel_job`.
pub async fn cancel_job(
    store: &JobStore,
    deployment_id: &str,
    job_id: &str,
) -> Result<(), String> {
    store.request_cancel(deployment_id, job_id).await
}

/// One server's jobs, newest first.
pub async fn list_jobs(store: &JobStore, deployment_id: &str) -> Vec<Job> {
    store.list(deployment_id).await
}

/// One job of that server, or `None` — including when the id belongs to another server.
pub async fn get_job(store: &JobStore, deployment_id: &str, job_id: &str) -> Option<Job> {
    store.get(deployment_id, job_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_ctx::InMemoryRuntimeContext;
    use crate::runtime::jobs::JobMode;

    const A: &str = "https://a.example.com";
    const B: &str = "https://b.example.com";

    fn job_on(deployment_id: &str, issue: &str) -> Job {
        Job::new(
            deployment_id.to_string(),
            issue.to_string(),
            JobMode::Execute,
            "r".into(),
            "m".into(),
        )
    }

    /// The stream and update events of one job reach that job's conversation and nothing else.
    #[tokio::test]
    async fn job_events_are_scoped_to_the_job_and_its_server() {
        let ctx = InMemoryRuntimeContext::new();
        ctx.register_deployment(A);
        let job = job_on(A, "A-1");

        emit_update(&ctx, &job);

        let events = ctx.drain_emitted();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].name, EVENT_JOB_UPDATE);
        assert_eq!(
            events[0].scope,
            EventScope::Conversation {
                deployment_id: A.to_string(),
                conversation_id: job.id.clone(),
            }
        );
        // The payload names its own server, so a page listening with an `Any` target can check
        // for itself. One wire name across the whole runtime — `Job`, `SupervisedJob`,
        // `AgentSession` and `JobStreamEvent` all serialise it as `server`, which is what the
        // desktop app sent and therefore what that re-check is written against.
        assert_eq!(events[0].payload["server"], A);
    }

    /// RLY-5-114. agy on issue work: refused a file read headless, exit 0, `response: ""`, the reason
    /// on stderr. The job used to be marked done with an empty answer; it is a failed job, and the
    /// runner's own line is why.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_job_that_answers_nothing_fails_with_the_runner_s_reason() {
        use std::os::unix::fs::PermissionsExt;
        let mem = InMemoryRuntimeContext::new();
        mem.register_deployment(A);
        mem.ui_script().push_decision(crate::runtime::NativeDecision::Approved);
        let dir = mem.dir().to_path_buf();
        let script = dir.join("fake-agy.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'jetski: a tool required the \"read_file\" permission' >&2\nprintf '{\"event\":\"result\",\"result\":{\"conversation_id\":\"c1\",\"response\":\"\"}}\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ctx: SharedRuntime = std::sync::Arc::new(mem);

        let preset = crate::runtime::runners::cli_preset("antigravity").expect("preset");
        let runner = crate::runtime::runners::add_runner(
            &ctx,
            A,
            Runner::Cli(crate::runtime::runners::CliRunner {
                id: String::new(),
                r#type: "antigravity".into(),
                name: "fake agy".into(),
                binary: script.display().to_string(),
                args_template: preset.args_template.iter().map(|s| s.to_string()).collect(),
                stdin_mode: "arg".into(),
                models: vec![],
                cwd_required: true,
                env: Default::default(),
                native_session: preset.native_session.as_ref().map(crate::runtime::runners::NativeSessionSpec::from),
                default_mode: None,
                default_effort: None,
            }),
        )
        .await
        .expect("register");

        let store = JobStore::new(2);
        let job = dispatch(
            &ctx,
            &store,
            DispatchInput {
                issue_code: "IST-4".into(),
                mode: JobMode::Execute,
                runner_id: runner.id().to_string(),
                model: String::new(),
                prompt: "위 작업을 실제 구현하라.".into(),
                cwd: Some(dir.display().to_string()),
                messages: vec![],
                previous_session_id: None,
                deployment_id: A.into(),
                workspace_id: None,
            },
        )
        .await
        .expect("dispatched");

        let mut done = None;
        for _ in 0..200 {
            let j = get_job(&store, A, &job.id).await.expect("job");
            if !matches!(j.status, jobs::JobStatus::Queued | jobs::JobStatus::Running) {
                done = Some(j);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let j = done.expect("the job finished");
        assert!(matches!(j.status, jobs::JobStatus::Failed), "{:?}", j.status);
        let error = j.error.clone().unwrap_or_default();
        assert!(error.contains("\"read_file\" permission"), "the runner's reason: {error}");
        assert!(!j.messages.iter().any(|m| m.role == "assistant"), "no empty assistant turn is recorded");
    }

    /// The same guarantee `sessions` has: another server's job id is not reachable.
    #[tokio::test]
    async fn a_job_of_one_deployment_is_not_reachable_through_another() {
        let store = JobStore::new(2);
        let job = job_on(A, "A-1");
        let id = job.id.clone();
        store.insert(job).await;

        assert!(get_job(&store, A, &id).await.is_some());
        assert!(get_job(&store, B, &id).await.is_none());
        assert!(list_jobs(&store, B).await.is_empty());
        assert!(cancel_job(&store, B, &id).await.is_err());
        assert!(cancel_job(&store, A, &id).await.is_ok());
    }

    /// Two servers pointing at the same checkout share one lock; two different checkouts do not.
    #[tokio::test]
    async fn the_work_tree_lock_ignores_which_server_asked() {
        let store = JobStore::new(4);
        let a = store.worktree_lock(std::path::Path::new("/w/tree")).await;
        let b = store.worktree_lock(std::path::Path::new("/w/tree")).await;
        let other = store.worktree_lock(std::path::Path::new("/w/other")).await;

        let held = a.lock_owned().await;
        assert!(b.try_lock().is_err(), "the same tree must serialise");
        assert!(other.try_lock().is_ok(), "a different tree must not");
        drop(held);
        assert!(b.try_lock().is_ok());
    }
}
