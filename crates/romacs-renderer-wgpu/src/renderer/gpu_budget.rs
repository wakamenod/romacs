//! One ceiling for the GPU textures the render thread owns per frame window.
//!
//! A ceiling that saw only the snapshot pool would constrain the wrong thing:
//! a pooled RGBA8 texture at 2560x1440 is about 15 MB, while a
//! single window's glyph atlas can reach 288 MB (8 pages of 2048² across three
//! materials). The budget therefore has two sides:
//!
//! * `pooled_bytes` is exact by construction. Only [`SnapshotPool`] moves it,
//!   and a pooled texture cannot be allocated or released anywhere else.
//!   Every window-sized texture goes through the pool.
//! * `unpooled_bytes` is a census: each frame window's glyph-atlas pages,
//!   which the renderer re-reports once per frame from live state, so a page
//!   that was freed reports zero on the next frame rather than staying charged
//!   forever.
//!
//! [`SnapshotPool`]: super::snapshot_pool::SnapshotPool

use std::collections::BTreeMap;
use std::num::NonZeroU64;

/// Who holds an unpooled GPU allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GpuBudgetOwner {
    /// One GUI frame window, keyed by its Emacs frame id.
    FrameWindow(u64),
}

/// A GPU allocation the pool does not hand out, and therefore cannot count
/// by construction: the census key, beside the entry's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnpooledTexture {
    /// Every resident glyph-atlas page of one frame window.
    ///
    /// This is also how filled-box cursor cells reach the budget. A retained
    /// cursor cell is a CPU glyph buffer plus a scissor rect and costs no GPU
    /// bytes of its own; what it actually does is pin atlas glyphs, so the
    /// pages it holds resident are counted here and not twice.
    GlyphAtlas,
}

/// Why a request for GPU memory was refused.
///
/// Carries the three numbers needed to judge the refusal, because a bare
/// "out of budget" is not evidence: a caller that degrades has to be able to
/// log what it degraded against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetExceeded {
    pub requested_bytes: u64,
    pub in_use_bytes: u64,
    pub limit_bytes: NonZeroU64,
}

impl std::fmt::Display for BudgetExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "GPU budget exceeded: {} bytes requested with {} in use of {}",
            self.requested_bytes,
            self.in_use_bytes,
            self.limit_bytes.get()
        )
    }
}

impl std::error::Error for BudgetExceeded {}

/// Environment override for the ceiling, in mebibytes.
const LIMIT_ENV: &str = "ROMACS_GPU_BUDGET_MB";

/// Room for a handful of frame windows at a large size: about 350 MB per
/// window at 2560x1440 with a fully populated atlas.
const DEFAULT_LIMIT_BYTES: u64 = 1024 * 1024 * 1024;

/// Accounting for every full-frame GPU texture the render thread owns.
pub struct GpuBudget {
    limit_bytes: NonZeroU64,
    pooled_bytes: u64,
    /// Keyed by owner so a second frame window adds to the census instead of
    /// replacing the first window's entry.
    unpooled: BTreeMap<(GpuBudgetOwner, UnpooledTexture), u64>,
    /// Maintained alongside `unpooled` so a decision costs no map walk.
    unpooled_bytes: u64,
}

impl GpuBudget {
    pub fn new() -> Self {
        let limit = std::env::var(LIMIT_ENV)
            .ok()
            .and_then(|megabytes| megabytes.trim().parse::<u64>().ok())
            .and_then(|megabytes| NonZeroU64::new(megabytes.saturating_mul(1024 * 1024)))
            .unwrap_or_else(|| {
                NonZeroU64::new(DEFAULT_LIMIT_BYTES).expect("non-zero default limit")
            });
        Self::with_limit_bytes(limit)
    }

    pub(crate) fn with_limit_bytes(limit_bytes: NonZeroU64) -> Self {
        Self {
            limit_bytes,
            pooled_bytes: 0,
            unpooled: BTreeMap::new(),
            unpooled_bytes: 0,
        }
    }

    pub fn limit_bytes(&self) -> NonZeroU64 {
        self.limit_bytes
    }

    pub fn pooled_bytes(&self) -> u64 {
        self.pooled_bytes
    }

    pub fn unpooled_bytes(&self) -> u64 {
        self.unpooled_bytes
    }

    pub(crate) fn in_use_bytes(&self) -> u64 {
        self.pooled_bytes.saturating_add(self.unpooled_bytes)
    }

    /// Charge `bytes` to the pool, or refuse and charge nothing.
    ///
    /// Checking and charging are one operation so that a caller cannot ask
    /// whether a request fits and then charge a different number.
    pub(crate) fn try_charge_pooled(&mut self, bytes: u64) -> Result<(), BudgetExceeded> {
        let in_use = self.in_use_bytes();
        if in_use.saturating_add(bytes) > self.limit_bytes.get() {
            return Err(BudgetExceeded {
                requested_bytes: bytes,
                in_use_bytes: in_use,
                limit_bytes: self.limit_bytes,
            });
        }
        self.pooled_bytes += bytes;
        Ok(())
    }

    pub(crate) fn refund_pooled(&mut self, bytes: u64) {
        self.pooled_bytes = self.pooled_bytes.saturating_sub(bytes);
    }

    /// Report what one unpooled texture currently costs its owner.
    ///
    /// Set semantics, not accumulate: re-reporting the same `(owner, kind)`
    /// replaces the previous figure, so the per-frame re-report cannot inflate
    /// the census, and `0` retires the entry.
    ///
    /// Private to the budget, and deliberately: it is the one signature that
    /// can pair any category with any number. Reporters reach it through the
    /// narrow method below.
    fn record_unpooled(&mut self, owner: GpuBudgetOwner, kind: UnpooledTexture, bytes: u64) {
        let previous = if bytes == 0 {
            self.unpooled.remove(&(owner, kind))
        } else {
            self.unpooled.insert((owner, kind), bytes)
        }
        .unwrap_or(0);
        self.unpooled_bytes = self.unpooled_bytes.saturating_sub(previous) + bytes;
    }

    /// Report what every resident glyph-atlas page of one frame window costs.
    ///
    /// The atlas is a page count that grows and shrinks, so it reports bytes
    /// directly, through its own method rather than a category argument.
    pub(crate) fn record_glyph_atlas_bytes(&mut self, owner: GpuBudgetOwner, bytes: u64) {
        self.record_unpooled(owner, UnpooledTexture::GlyphAtlas, bytes);
    }

    /// Retire every census entry belonging to a frame window that is gone.
    ///
    /// Without this a destroyed window's atlas stays charged forever, and the budget refuses leases for memory nothing holds.
    ///
    /// Takes a frame id rather than a [`GpuBudgetOwner`] because the
    /// renderer's own entries have no such moment: its textures outlive every
    /// window and are released with the renderer. Being unable to name it here
    /// is the point.
    pub(crate) fn forget_frame_window(&mut self, frame_window: u64) {
        let gone = GpuBudgetOwner::FrameWindow(frame_window);
        let mut retired = 0u64;
        self.unpooled.retain(|(entry_owner, _), bytes| {
            let keep = *entry_owner != gone;
            if !keep {
                retired += *bytes;
            }
            keep
        });
        self.unpooled_bytes = self.unpooled_bytes.saturating_sub(retired);
    }
}

impl Default for GpuBudget {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
