//! The built-in model's five commands (`command_names::LOCALMODEL_COMMANDS`), the settings window's
//! bundled page's alone: the capability grants them to window `settings`, and
//! `window_login::passes_gate` lets them through only while that window's committed document is
//! `settings.html`. Each answers the state after it (`Status`); progress is read by calling
//! `localmodel_status` again — there are no events.

use tauri::{AppHandle, Manager};

use crate::commands_settings::IpcError;
use crate::runtime::SharedRuntime;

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

#[tauri::command]
pub fn localmodel_status(app: AppHandle) -> Result<Status, IpcError> {
    Ok(state_of(&app)?.status(&machine::this()))
}

/// Downloads the engine (when missing) and model `id` in the background. Refused on a computer
/// that is not supported, for a model it does not know or that does not fit in RAM, when the disk
/// has less than what is needed plus 1 GiB, and while another download or removal runs.
#[tauri::command]
pub fn localmodel_download(app: AppHandle, id: String) -> Result<Status, IpcError> {
    let (state, ctx) = (state_of(&app)?, runtime_of(&app)?);
    let here = machine::this();
    let model = state.check_download(&id, &here, machine::free_disk(state.layout.root()))?;
    state.start_download(ctx, model)?;
    Ok(state.status(&here))
}

/// Stops the download. What came is kept for the next try.
#[tauri::command]
pub fn localmodel_cancel(app: AppHandle) -> Result<Status, IpcError> {
    let state = state_of(&app)?;
    state.cancel();
    Ok(state.status(&machine::this()))
}

/// Stops the server and removes the model file and the runner record.
#[tauri::command]
pub async fn localmodel_remove(app: AppHandle) -> Result<Status, IpcError> {
    let (state, ctx) = (state_of(&app)?, runtime_of(&app)?);
    state.remove(ctx.as_ref()).await?;
    Ok(state.status(&machine::this()))
}

/// Stops the server and clears a failure, the server's or the last download's: the next
/// conversation starts it again.
#[tauri::command]
pub async fn localmodel_stop(app: AppHandle) -> Result<Status, IpcError> {
    let state = state_of(&app)?;
    state.stop().await;
    Ok(state.status(&machine::this()))
}
