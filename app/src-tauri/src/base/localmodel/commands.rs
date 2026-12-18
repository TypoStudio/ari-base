//! The built-in model's thirteen commands (`command_names::LOCALMODEL_COMMANDS`), the settings window's
//! bundled page's: the capability grants them to window `settings`, and
//! `window_login::passes_gate` lets them through only while that window's committed document is
//! `settings.html`. Four of them (`command_names::LOCALMODEL_GUIDE`: status, download, pause, use)
//! are also the setup window's card's, granted to window `guide` and answered only to its bundled
//! `guide.html`. A page sends ids only — a catalog id, or an `f_…`/`h_…` id this module minted —
//! never a path or URL. Progress is read by calling `localmodel_status` again — there are no events.
//! Scanning (`localmodel_found`) and fetching (`localmodel_hub`) happen only when asked with
//! `rescan`/`refresh`; `false` answers what is kept.

use tauri::{AppHandle, Manager};

use crate::commands_settings::IpcError;
use crate::runtime::SharedRuntime;

use super::found::FoundList;
use super::hub::HubList;
use super::{machine, SharedLocalModel, Status};

fn state_of(app: &AppHandle) -> Result<SharedLocalModel, IpcError> {
    app.try_state::<SharedLocalModel>()
        .map(|s| s.inner().clone())
        .ok_or_else(|| IpcError::new("UNAVAILABLE", "내장 모델을 쓸 수 없습니다.".to_string()))
}

fn runtime_of(app: &AppHandle) -> Result<SharedRuntime, IpcError> {
    app.try_state::<SharedRuntime>()
        .map(|s| s.inner().clone())
        .ok_or_else(|| IpcError::new("UNAVAILABLE", "에이전트 저장소를 열지 못했습니다.".to_string()))
}

/// This computer, refused when the module cannot run on it.
fn supported() -> Result<machine::Machine, IpcError> {
    let here = machine::this();
    match machine::unsupported(&here) {
        Some(reason) => Err(IpcError::new("UNSUPPORTED", reason.to_string())),
        None => Ok(here),
    }
}

#[tauri::command]
pub fn localmodel_status(app: AppHandle) -> Result<Status, IpcError> {
    Ok(state_of(&app)?.status(&machine::this()))
}

/// Downloads the engine (when missing) and model `id` — a catalog id, or a hub id of the last
/// fetch — in the background, and adds it as the default. Refused on a computer that is not
/// supported, for a model it does not know or that does not fit in RAM, when the disk has less than
/// what is needed plus 1 GiB, when the list is full, and while another job runs.
#[tauri::command]
pub fn localmodel_download(app: AppHandle, id: String) -> Result<Status, IpcError> {
    let (state, ctx) = (state_of(&app)?, runtime_of(&app)?);
    let here = machine::this();
    let target = state.check_download(&id, &here, machine::free_disk(state.layout.shared_root()))?;
    state.start_download(ctx, target)?;
    Ok(state.status(&here))
}

/// Pauses the download: it stops, and what came is kept — `paused` in the status once the job has
/// ended, across a restart too. `localmodel_download` of its id goes on from there.
#[tauri::command]
pub fn localmodel_cancel(app: AppHandle) -> Result<Status, IpcError> {
    let state = state_of(&app)?;
    state.cancel();
    Ok(state.status(&machine::this()))
}

/// Deletes a paused download's kept bytes and its record; the next download of it starts over.
/// Refused while a job runs.
#[tauri::command]
pub fn localmodel_discard(app: AppHandle) -> Result<Status, IpcError> {
    let state = state_of(&app)?;
    state.discard()?;
    Ok(state.status(&machine::this()))
}

/// Stops added model `id`'s server and takes it off the list (and the runner record with the last
/// one): the module's own file is deleted unless another Ari app uses it, a found one only
/// forgotten.
#[tauri::command]
pub async fn localmodel_remove(app: AppHandle, id: String) -> Result<Status, IpcError> {
    let (state, ctx) = (state_of(&app)?, runtime_of(&app)?);
    state.remove(ctx.as_ref(), &id).await?;
    Ok(state.status(&machine::this()))
}

/// Stops added model `id`'s server — every one when no id — and clears a failure, the server's or
/// the last job's: the next conversation starts it again.
#[tauri::command]
pub async fn localmodel_stop(app: AppHandle, id: Option<String>) -> Result<Status, IpcError> {
    let state = state_of(&app)?;
    state.stop(id.as_deref()).await;
    Ok(state.status(&machine::this()))
}

/// The GGUF files other programs keep here: scanned again when `rescan`, else as last scanned.
#[tauri::command]
pub async fn localmodel_found(app: AppHandle, rescan: bool) -> Result<FoundList, IpcError> {
    let state = state_of(&app)?;
    if !rescan {
        return Ok(state.found_list());
    }
    state.rescan(supported()?.ram).await
}

/// The file dialog of this computer, for one GGUF to run where it is. The list as it was when the
/// dialog is cancelled.
#[tauri::command]
pub async fn localmodel_pick_file(app: AppHandle) -> Result<FoundList, IpcError> {
    let (state, ctx) = (state_of(&app)?, runtime_of(&app)?);
    state.pick_file(ctx, supported()?.ram).await
}

/// Adds a found model as the default — at once, or after fetching its engine in the background —
/// without starting it; for a model added already, makes it the default. A turn starts a server.
#[tauri::command]
pub async fn localmodel_use(app: AppHandle, id: String) -> Result<Status, IpcError> {
    let (state, ctx) = (state_of(&app)?, runtime_of(&app)?);
    let here = machine::this();
    let candidate = state.candidate(&id, &here)?;
    state.start_use(ctx, candidate).await?;
    Ok(state.status(&here))
}

/// The live list from Hugging Face, or with `query` a search of it: fetched again when `refresh`
/// (at most once a minute for each), else as last fetched — `false` never touches the network.
#[tauri::command]
pub async fn localmodel_hub(app: AppHandle, refresh: bool, query: Option<String>) -> Result<HubList, IpcError> {
    let state = state_of(&app)?;
    let here = if refresh { supported()? } else { machine::this() };
    Ok(state.hub_list(refresh, query.as_deref(), here.ram).await)
}

/// Downloads LoRA adapter `lora` — a hub id of the last search — in the background and adds it to
/// added model `model`: a conversation can then pick the model with it on. Refused for a model
/// not added, of the MLX engine or of another architecture, for an adapter it does not know, when
/// the disk is short, and while another job runs.
#[tauri::command]
pub async fn localmodel_lora_download(app: AppHandle, model: String, lora: String) -> Result<Status, IpcError> {
    let (state, ctx) = (state_of(&app)?, runtime_of(&app)?);
    let here = supported()?;
    let (adapter, fetch) = state.check_lora(&model, &lora, machine::free_disk(state.layout.shared_root())).await?;
    state.start_lora_download(ctx, model, adapter, fetch)?;
    Ok(state.status(&here))
}

/// The file dialog of this computer, for one LoRA adapter GGUF of model `model`'s architecture,
/// added to the model where it is. Nothing changes when the dialog is cancelled.
#[tauri::command]
pub async fn localmodel_lora_pick(app: AppHandle, model: String) -> Result<Status, IpcError> {
    let (state, ctx) = (state_of(&app)?, runtime_of(&app)?);
    let here = supported()?;
    state.pick_lora(ctx, &model).await?;
    Ok(state.status(&here))
}

/// Takes LoRA adapter `lora` off added model `model`: a downloaded file is deleted unless another
/// model or Ari app uses it, a picked one only forgotten.
#[tauri::command]
pub async fn localmodel_lora_remove(app: AppHandle, model: String, lora: String) -> Result<Status, IpcError> {
    let (state, ctx) = (state_of(&app)?, runtime_of(&app)?);
    state.remove_lora(ctx.as_ref(), &model, &lora).await?;
    Ok(state.status(&machine::this()))
}
