//! Preserve CPU closure between samples when the caller supplies the previous decision.
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Watermarks {
    pub reopen_below: f64,
    pub close_above: f64,
}

impl Default for Watermarks {
    fn default() -> Self {
        Self {
            reopen_below: 0.85,
            close_above: 0.92,
        }
    }
}

impl Watermarks {
    pub(crate) fn valid(&self) -> bool {
        self.reopen_below.is_finite()
            && self.close_above.is_finite()
            && self.reopen_below > 0.0
            && self.reopen_below < self.close_above
    }

    pub(crate) fn closed(&self, was_closed: bool, load: f64) -> bool {
        if was_closed {
            load >= self.reopen_below
        } else {
            load > self.close_above
        }
    }
}
