//! The platform layer.
//!
//! Everything above this module (controller, UI, config) is OS-agnostic and
//! talks only to [`AudioBackend`]. Each operating system provides one
//! implementation, selected at compile time by [`default_backend`].
//!
//! The model every backend exposes is the same:
//!
//! * a list of real **outputs** (speakers, headphones, Bluetooth devices…),
//! * one virtual **group** output that applications play into,
//! * a set of **members**: outputs the group is currently copied to, each
//!   with its own extra delay.
//!
//! To add a platform: implement [`AudioBackend`] in a new file and wire it
//! into [`default_backend`].

use std::fmt;

use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
mod linux;
// Also built for tests so the placeholder is type-checked on every platform.
#[cfg(any(test, not(target_os = "linux")))]
mod stub;

/// Stable, backend-defined identifier of an output device. Opaque to the
/// rest of the app; it only has to stay the same across reconnects so the
/// saved configuration keeps matching.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(pub String);

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputKind {
    Bluetooth,
    Internal,
    Usb,
    Hdmi,
    Virtual,
    Other,
}

impl OutputKind {
    pub fn label(self) -> &'static str {
        match self {
            OutputKind::Bluetooth => "Bluetooth",
            OutputKind::Internal => "Built-in",
            OutputKind::Usb => "USB",
            OutputKind::Hdmi => "HDMI",
            OutputKind::Virtual => "Virtual",
            OutputKind::Other => "Output",
        }
    }
}

/// A real output device as the OS reports it right now.
#[derive(Clone, Debug)]
pub struct OutputDevice {
    pub id: DeviceId,
    pub name: String,
    pub kind: OutputKind,
    /// 0.0 ..= 1.0
    pub volume: f32,
    pub muted: bool,
}

/// An output the group is currently being copied to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberStatus {
    pub device: DeviceId,
    pub delay_ms: u32,
}

/// State of the virtual group output.
#[derive(Clone, Debug, Default)]
pub struct GroupStatus {
    /// The virtual output exists.
    pub active: bool,
    pub volume: f32,
    pub muted: bool,
    /// The virtual output is the system default output.
    pub is_default: bool,
    pub members: Vec<MemberStatus>,
}

/// Everything the backend can observe, taken in one go.
#[derive(Clone, Debug, Default)]
pub struct BackendSnapshot {
    pub outputs: Vec<OutputDevice>,
    pub group: GroupStatus,
}

/// What a backend can do. The UI hides controls a backend does not support.
#[derive(Clone, Copy, Debug, Default)]
pub struct Capabilities {
    pub per_output_delay: bool,
    pub max_delay_ms: u32,
    pub per_output_volume: bool,
    pub group_volume: bool,
    pub system_default: bool,
}

#[derive(Debug)]
pub enum BackendError {
    /// This platform (or this feature on it) has no implementation yet.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Unsupported(String),
    /// A required system tool is not installed.
    MissingTool(String),
    /// A system tool ran and reported a failure.
    Command { command: String, message: String },
    /// The system answered with something we could not understand.
    Parse(String),
    Io(std::io::Error),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendError::Unsupported(what) => write!(f, "{what}"),
            BackendError::MissingTool(tool) => write!(f, "`{tool}` is not installed"),
            BackendError::Command { command, message } => {
                write!(f, "`{command}` failed: {message}")
            }
            BackendError::Parse(what) => write!(f, "unexpected answer from the system: {what}"),
            BackendError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BackendError {}

impl From<std::io::Error> for BackendError {
    fn from(e: std::io::Error) -> Self {
        BackendError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, BackendError>;

/// The one interface the rest of the app uses to touch the OS audio system.
///
/// Calls are synchronous and may block briefly; the controller runs them on
/// its own thread. Every method must be idempotent: asking for a state that
/// already holds is not an error.
pub trait AudioBackend: Send {
    /// Human-readable name, e.g. "PipeWire".
    fn name(&self) -> &'static str;

    fn capabilities(&self) -> Capabilities;

    /// Observe outputs and the group. Must not change anything audible.
    fn snapshot(&mut self) -> Result<BackendSnapshot>;

    /// Create the virtual group output (no members yet).
    fn start(&mut self) -> Result<()>;

    /// Remove all members and the virtual output, and hand the system
    /// default back to whatever it was before.
    fn stop(&mut self) -> Result<()>;

    /// Start copying the group to `device`, delayed by `delay_ms`.
    fn add_member(&mut self, device: &DeviceId, delay_ms: u32) -> Result<()>;

    fn remove_member(&mut self, device: &DeviceId) -> Result<()>;

    fn set_member_delay(&mut self, device: &DeviceId, delay_ms: u32) -> Result<()>;

    /// Volume of a real output, 0.0 ..= 1.0.
    fn set_output_volume(&mut self, device: &DeviceId, volume: f32) -> Result<()>;

    fn set_output_muted(&mut self, device: &DeviceId, muted: bool) -> Result<()>;

    /// Volume of the group as a whole, 0.0 ..= 1.0.
    fn set_group_volume(&mut self, volume: f32) -> Result<()>;

    fn set_group_muted(&mut self, muted: bool) -> Result<()>;

    /// Make the group the system default output (`true`), or give the
    /// default back to the previous output (`false`).
    fn set_group_default(&mut self, on: bool) -> Result<()>;
}

/// The backend for the OS this binary was built for.
pub fn default_backend() -> Result<Box<dyn AudioBackend>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::PipeWireBackend::new()?))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Box::new(stub::StubBackend))
    }
}
