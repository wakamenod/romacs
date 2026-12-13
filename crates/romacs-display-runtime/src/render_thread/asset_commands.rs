//! Asset and embedded-content render commands.

use super::RenderApp;
use crate::thread_comm::AssetCommand;

impl RenderApp {
    pub(super) fn handle_asset(&mut self, cmd: AssetCommand) {
        match cmd {
            AssetCommand::ImageLoadDecoded { load, decoded } => {
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.upload_semantic_image(load, &decoded);
                }
            }
            AssetCommand::ImageRetire { image } => {
                tracing::debug!("Retiring image {} after its last presentation", image);
                if let Some(ref mut renderer) = self.renderer {
                    renderer.retire_image(image);
                }
            }
            // Models load on their own thread and need no renderer until
            // upload.
            AssetCommand::ModelCreate { id, meshes, view, background, width, height } => {
                self.handle_model_create(id, meshes, view, background, (width, height));
            }
            AssetCommand::ModelUpdate { id, req, change } => {
                self.handle_model_update(id, req, change);
            }
            AssetCommand::ModelFree { id } if self.documents.contains(id) => self.handle_document_free(id),
            AssetCommand::ModelFree { id } => {
                self.handle_model_free(id);
                // Another process's pictures may show as it: unbound, and
                // freed in the renderer (a second free is nothing).
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                self.free_external_surface(id);
            }
            AssetCommand::DocumentCreate { id, path, password, width, height } => {
                self.handle_document_create(id, path, password, (width, height));
            }
            AssetCommand::DocumentUpdate { id, change } => self.handle_document_update(id, change),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            AssetCommand::ExternalFramesAttach { stream_id, stream } => {
                self.handle_external_frames_attach(crate::external_frames::StreamId(stream_id), stream);
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            AssetCommand::ExternalFramesDetach { stream_id } => {
                self.handle_external_frames_detach(crate::external_frames::StreamId(stream_id));
            }
            AssetCommand::DebugSimulateDeviceLoss => {
                tracing::warn!(
                    "simulating wgpu device loss (debug): rebuilding GPU state on the next pass"
                );
                self.device_lost.mark_lost_now();
                // Guarantee another event-loop pass observes the latch even
                // on an otherwise idle session: dirty content plus explicit
                // redraw requests keep the loop awake until recovery runs.
                self.frame_windows.mark_top_level_dirty();
                self.frame_windows
                    .for_each_top_level_window(|window_state| window_state.request_redraw());
            }
        }
    }
}
