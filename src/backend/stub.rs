//! Placeholder backend for platforms that are not implemented yet.
//!
//! It lets the app build and open everywhere; every operation reports that
//! the platform is unsupported. Replace it per OS with a real backend:
//!
//! * **Windows** — WASAPI: capture the default render endpoint in loopback
//!   mode and render the stream to each selected endpoint, with a ring
//!   buffer per endpoint for the delay. (No virtual device without a
//!   driver, so the "group" is the current default endpoint.)
//! * **macOS** — CoreAudio: create a Multi-Output aggregate device with
//!   `AudioHardwareCreateAggregateDevice`; per-device delay maps to the
//!   sub-device drift/latency settings.

use super::{AudioBackend, BackendError, BackendSnapshot, Capabilities, DeviceId, Result};

#[cfg(target_os = "windows")]
const PLATFORM: &str = "Windows";
#[cfg(target_os = "macos")]
const PLATFORM: &str = "macOS";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const PLATFORM: &str = "this platform";

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub struct StubBackend;

fn unsupported<T>() -> Result<T> {
    Err(BackendError::Unsupported(format!(
        "MultiOut does not support {PLATFORM} yet"
    )))
}

impl AudioBackend for StubBackend {
    fn name(&self) -> &'static str {
        "none"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn snapshot(&mut self) -> Result<BackendSnapshot> {
        unsupported()
    }

    fn start(&mut self) -> Result<()> {
        unsupported()
    }

    fn stop(&mut self) -> Result<()> {
        Ok(())
    }

    fn add_member(&mut self, _device: &DeviceId, _delay_ms: u32) -> Result<()> {
        unsupported()
    }

    fn remove_member(&mut self, _device: &DeviceId) -> Result<()> {
        Ok(())
    }

    fn set_member_delay(&mut self, _device: &DeviceId, _delay_ms: u32) -> Result<()> {
        unsupported()
    }

    fn set_output_volume(&mut self, _device: &DeviceId, _volume: f32) -> Result<()> {
        unsupported()
    }

    fn set_output_muted(&mut self, _device: &DeviceId, _muted: bool) -> Result<()> {
        unsupported()
    }

    fn set_group_volume(&mut self, _volume: f32) -> Result<()> {
        unsupported()
    }

    fn set_group_muted(&mut self, _muted: bool) -> Result<()> {
        unsupported()
    }

    fn set_group_default(&mut self, _on: bool) -> Result<()> {
        unsupported()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_unsupported_instead_of_pretending() {
        let mut backend = StubBackend;
        assert!(matches!(backend.snapshot(), Err(BackendError::Unsupported(_))));
        assert!(matches!(backend.start(), Err(BackendError::Unsupported(_))));
        assert!(backend.stop().is_ok());
        assert!(!backend.capabilities().per_output_delay);
    }
}
