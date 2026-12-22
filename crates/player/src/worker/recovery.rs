//! Tolerance for damaged media.

use anyhow::Result;
use videox_native::InvalidData;

const MAX_CONSECUTIVE: u8 = 16;

pub(crate) fn is_invalid_data(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<InvalidData>())
}

/// Counts consecutive damaged packets. FFmpeg can reject a single access unit
/// and decode the next one normally, but the retries must end, even when
/// draining at the end of input.
#[derive(Default)]
pub(crate) struct Recovery(u8);

impl Recovery {
    /// Skip a damaged packet. Returns whether it starts a new run of errors, or
    /// the error itself when it is fatal or the run got too long.
    pub fn reject(&mut self, e: anyhow::Error) -> Result<bool> {
        if !is_invalid_data(&e) {
            return Err(e);
        }
        self.0 += 1;
        if self.0 >= MAX_CONSECUTIVE {
            return Err(e.context(format!("{MAX_CONSECUTIVE} consecutive media errors")));
        }
        Ok(self.0 == 1)
    }
    /// Something decoded, so the next error starts a new run.
    pub fn succeeded(&mut self) {
        self.0 = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_data_recovery_is_bounded() {
        let mut state = Recovery::default();
        for n in 0..15 {
            assert_eq!(state.reject(InvalidData.into()).unwrap(), n == 0);
        }
        let terminal = state.reject(InvalidData.into()).unwrap_err();
        assert!(
            is_invalid_data(&terminal),
            "context-wrapped terminal InvalidData must stay classified as invalid data"
        );
        state.succeeded();
        assert!(state.reject(InvalidData.into()).unwrap());
        assert!(state.reject(anyhow::anyhow!("fatal")).is_err());
    }
}
