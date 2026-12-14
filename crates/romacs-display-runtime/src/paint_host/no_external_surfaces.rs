//! Off Linux no other process's pictures reach the display
//! (`crate::external_frames` imports DMA-BUFs): every stream is refused, none
//! is attached, and a binding goes nowhere. The calls keep Linux's shapes,
//! so the evaluator's side stays the same everywhere.

use std::os::unix::net::UnixStream;

use super::PaintSender;

/// Why a stream is refused.
const NO_EXTERNAL_FRAMES: &str = "other processes' frames are shown on Linux only";

impl PaintSender {
    /// The browser helper's stream: none here, so 0, which no stream is.
    #[must_use]
    pub fn browser_stream(&self) -> u64 { 0 }

    /// Refused: no stream is read here.
    ///
    /// # Errors
    /// Always.
    pub fn reattach_external_frames(&self, _stream_id: u64, _stream: UnixStream) -> Result<bool, String> {
        Err(NO_EXTERNAL_FRAMES.to_owned())
    }

    /// Refused: no stream is read here.
    ///
    /// # Errors
    /// Always.
    pub fn attach_external_frames(&self, _stream: UnixStream) -> Result<u64, String> {
        Err(NO_EXTERNAL_FRAMES.to_owned())
    }

    /// No stream was attached, so none is detached.
    ///
    /// # Errors
    /// Never.
    pub fn detach_external_frames(&self, _stream_id: u64) -> Result<bool, String> { Ok(false) }

    /// No stream is attached.
    #[must_use]
    pub fn external_frames_attached(&self, _stream_id: u64) -> bool { false }

    /// Nothing paints, so the binding goes nowhere.
    pub fn bind_external_surface(&self, _stream_id: u64, _producer: u64, _surface: u32) {}

    /// No producer was bound.
    pub fn unbind_external_surface(&self, _stream_id: u64, _producer: u64) -> Option<u32> { None }
}
