//! OS-agnostic brain between the UI and the backend.
//!
//! It owns the backend on a worker thread, keeps the saved [`Config`] (what
//! the user wants), and repeatedly makes the backend match it: devices that
//! reconnect are picked up again, loopbacks that died are restarted. The UI
//! only sends [`Command`]s and draws the [`Snapshot`]s it gets back.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::backend::{
    AudioBackend, BackendSnapshot, Capabilities, DeviceId, GroupStatus, OutputDevice,
};
use crate::config::Config;

/// How often the system is re-checked when nothing else happens.
const POLL: Duration = Duration::from_millis(1500);

#[derive(Clone, Debug)]
pub enum Command {
    SetEnabled(bool),
    SetMakeDefault(bool),
    SetSelected(DeviceId, bool),
    SetDelay(DeviceId, u32),
    SetOutputVolume(DeviceId, f32),
    SetOutputMuted(DeviceId, bool),
    SetGroupVolume(f32),
    SetGroupMuted(bool),
    Refresh,
    Shutdown,
}

impl Command {
    /// Two commands where only the later one matters (slider drags).
    fn supersedes(&self, earlier: &Command) -> bool {
        use Command::*;
        match (self, earlier) {
            (SetOutputVolume(a, _), SetOutputVolume(b, _)) => a == b,
            (SetDelay(a, _), SetDelay(b, _)) => a == b,
            (SetGroupVolume(_), SetGroupVolume(_)) => true,
            (Refresh, Refresh) => true,
            _ => false,
        }
    }
}

/// Everything the UI needs to draw one frame.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub backend_name: &'static str,
    pub caps: Capabilities,
    pub config: Config,
    pub outputs: Vec<OutputDevice>,
    pub group: GroupStatus,
    pub error: Option<String>,
}

pub struct Controller {
    tx: Sender<Command>,
    rx: Receiver<Snapshot>,
    done: Arc<Mutex<Receiver<()>>>,
    thread: Option<JoinHandle<()>>,
}

/// Lets another thread (a signal handler) shut the worker down and wait
/// until the backend has cleaned up.
#[derive(Clone)]
pub struct Stopper {
    tx: Sender<Command>,
    done: Arc<Mutex<Receiver<()>>>,
}

impl Stopper {
    /// Ask the worker to stop and wait (bounded) for the clean-up.
    pub fn stop_and_wait(&self, timeout: Duration) {
        let _ = self.tx.send(Command::Shutdown);
        if let Ok(done) = self.done.lock() {
            // The worker never sends; it drops its end when finished.
            let _ = done.recv_timeout(timeout);
        }
    }
}

impl Controller {
    /// Start the worker. `notify` is called (from the worker thread) each
    /// time a new snapshot is ready.
    pub fn spawn(
        backend: Box<dyn AudioBackend>,
        config: Config,
        notify: impl Fn() + Send + 'static,
    ) -> Self {
        let (tx, cmd_rx) = mpsc::channel();
        let (snap_tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let _ = tx.send(Command::Refresh);
        let thread = thread::Builder::new()
            .name("multiout-controller".into())
            .spawn(move || {
                worker(backend, config, cmd_rx, snap_tx, notify);
                // Only now is the backend torn down: release the waiters.
                drop(done_tx);
            })
            .expect("spawn controller thread");
        Self {
            tx,
            rx,
            done: Arc::new(Mutex::new(done_rx)),
            thread: Some(thread),
        }
    }

    pub fn stopper(&self) -> Stopper {
        Stopper {
            tx: self.tx.clone(),
            done: Arc::clone(&self.done),
        }
    }

    pub fn send(&self, command: Command) {
        let _ = self.tx.send(command);
    }

    /// Latest snapshot, if a new one arrived since the last call.
    pub fn latest(&self) -> Option<Snapshot> {
        self.rx.try_iter().last()
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // Wait for the worker so the backend gets to clean up (remove the
        // virtual output, restore the default) before the process exits.
        let _ = self.tx.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn worker(
    mut backend: Box<dyn AudioBackend>,
    mut config: Config,
    commands: Receiver<Command>,
    snapshots: Sender<Snapshot>,
    notify: impl Fn(),
) {
    let caps = backend.capabilities();
    let mut state = SyncState::default();
    let mut last = BackendSnapshot::default();

    'run: loop {
        let mut batch = Vec::new();
        match commands.recv_timeout(POLL) {
            Ok(command) => batch.push(command),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        batch.extend(commands.try_iter());

        let mut error: Option<String> = None;
        let mut note = |result: crate::backend::Result<()>| {
            if let Err(e) = result {
                error.get_or_insert(e.to_string());
            }
        };
        let before = serde_json::to_string(&config).unwrap_or_default();

        for command in coalesce(batch) {
            match command {
                Command::Shutdown => break 'run,
                Command::Refresh => {}
                Command::SetEnabled(on) => config.enabled = on,
                Command::SetMakeDefault(on) => {
                    config.make_default = on;
                    if on {
                        state.apply_default = true;
                    } else if caps.system_default {
                        note(backend.set_group_default(false));
                    }
                }
                Command::SetSelected(device, on) => {
                    config.devices.entry(device).or_default().selected = on;
                }
                Command::SetDelay(device, ms) => {
                    config.devices.entry(device).or_default().delay_ms = ms.min(caps.max_delay_ms);
                }
                Command::SetOutputVolume(device, volume) => {
                    note(backend.set_output_volume(&device, volume));
                }
                Command::SetOutputMuted(device, muted) => {
                    note(backend.set_output_muted(&device, muted));
                }
                Command::SetGroupVolume(volume) => note(backend.set_group_volume(volume)),
                Command::SetGroupMuted(muted) => note(backend.set_group_muted(muted)),
            }
        }

        match sync(backend.as_mut(), &mut config, &mut state) {
            Ok((snapshot, sync_error)) => {
                last = snapshot;
                if let Some(e) = sync_error {
                    error.get_or_insert(e);
                }
            }
            Err(e) => {
                error.get_or_insert(e.to_string());
            }
        }

        if serde_json::to_string(&config).unwrap_or_default() != before {
            if let Err(e) = config.save() {
                error.get_or_insert(format!("could not save settings: {e}"));
            }
        }

        let snapshot = Snapshot {
            backend_name: backend.name(),
            caps,
            config: config.clone(),
            outputs: last.outputs.clone(),
            group: last.group.clone(),
            error,
        };
        if snapshots.send(snapshot).is_err() {
            break;
        }
        notify();
    }
    // `backend` is dropped here, which tears the group down.
}

/// Keep only the last of each run of commands that overwrite one another.
fn coalesce(batch: Vec<Command>) -> Vec<Command> {
    let mut out: Vec<Command> = Vec::with_capacity(batch.len());
    for command in batch {
        out.retain(|earlier| !command.supersedes(earlier));
        out.push(command);
    }
    out
}

#[derive(Default)]
struct SyncState {
    /// Make the group the system default on the next sync. Set when the
    /// group starts or the user ticks the option — not on every poll, so
    /// the user can still pick another output in the system settings.
    apply_default: bool,
}

/// Make the backend match `config`. Returns the resulting observation and
/// the first problem met on the way (the rest is still attempted).
fn sync(
    backend: &mut dyn AudioBackend,
    config: &mut Config,
    state: &mut SyncState,
) -> crate::backend::Result<(BackendSnapshot, Option<String>)> {
    let caps = backend.capabilities();
    let mut snapshot = backend.snapshot()?;
    let mut changed = false;
    let mut error: Option<String> = None;
    let mut note = |result: crate::backend::Result<()>| {
        if let Err(e) = result {
            error.get_or_insert(e.to_string());
        }
    };

    // Remember device names so they can be shown while disconnected.
    for output in &snapshot.outputs {
        if let Some(device) = config.devices.get_mut(&output.id) {
            if device.name != output.name {
                device.name = output.name.clone();
            }
        }
    }

    if config.enabled {
        if !snapshot.group.active {
            match backend.start() {
                Ok(()) => {
                    changed = true;
                    state.apply_default = config.make_default;
                }
                Err(e) => return Ok((snapshot, Some(e.to_string()))),
            }
        }

        // Wanted = selected and currently connected.
        let wanted: Vec<(DeviceId, u32)> = config
            .devices
            .iter()
            .filter(|(id, d)| d.selected && snapshot.outputs.iter().any(|o| &o.id == *id))
            .map(|(id, d)| (id.clone(), d.delay_ms))
            .collect();

        for member in &snapshot.group.members {
            if !wanted.iter().any(|(id, _)| id == &member.device) {
                note(backend.remove_member(&member.device));
                changed = true;
            }
        }
        for (device, delay_ms) in &wanted {
            match snapshot.group.members.iter().find(|m| &m.device == device) {
                None => {
                    note(backend.add_member(device, *delay_ms));
                    changed = true;
                }
                Some(member) if member.delay_ms != *delay_ms => {
                    note(backend.set_member_delay(device, *delay_ms));
                    changed = true;
                }
                Some(_) => {}
            }
        }

        if state.apply_default && caps.system_default {
            note(backend.set_group_default(true));
            changed = true;
        }
        state.apply_default = false;
    } else {
        state.apply_default = false;
        if snapshot.group.active {
            note(backend.stop());
            changed = true;
        }
    }

    if changed {
        snapshot = backend.snapshot()?;
    }
    Ok((snapshot, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BackendError, MemberStatus, OutputKind, Result};
    use crate::config::DeviceConfig;

    /// In-memory backend: records what the controller asks for.
    #[derive(Default)]
    struct Fake {
        outputs: Vec<String>,
        active: bool,
        is_default: bool,
        members: Vec<MemberStatus>,
        fail_add: bool,
        default_calls: u32,
    }

    impl AudioBackend for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                per_output_delay: true,
                max_delay_ms: 2000,
                per_output_volume: true,
                group_volume: true,
                system_default: true,
            }
        }
        fn snapshot(&mut self) -> Result<BackendSnapshot> {
            Ok(BackendSnapshot {
                outputs: self
                    .outputs
                    .iter()
                    .map(|id| OutputDevice {
                        id: DeviceId(id.clone()),
                        name: format!("{id} name"),
                        kind: OutputKind::Other,
                        volume: 1.0,
                        muted: false,
                    })
                    .collect(),
                group: GroupStatus {
                    active: self.active,
                    volume: 1.0,
                    muted: false,
                    is_default: self.is_default,
                    members: self.members.clone(),
                },
            })
        }
        fn start(&mut self) -> Result<()> {
            self.active = true;
            Ok(())
        }
        fn stop(&mut self) -> Result<()> {
            self.active = false;
            self.is_default = false;
            self.members.clear();
            Ok(())
        }
        fn add_member(&mut self, device: &DeviceId, delay_ms: u32) -> Result<()> {
            if self.fail_add {
                return Err(BackendError::Unsupported("nope".into()));
            }
            self.members.retain(|m| &m.device != device);
            self.members.push(MemberStatus {
                device: device.clone(),
                delay_ms,
            });
            Ok(())
        }
        fn remove_member(&mut self, device: &DeviceId) -> Result<()> {
            self.members.retain(|m| &m.device != device);
            Ok(())
        }
        fn set_member_delay(&mut self, device: &DeviceId, delay_ms: u32) -> Result<()> {
            self.add_member(device, delay_ms)
        }
        fn set_output_volume(&mut self, _: &DeviceId, _: f32) -> Result<()> {
            Ok(())
        }
        fn set_output_muted(&mut self, _: &DeviceId, _: bool) -> Result<()> {
            Ok(())
        }
        fn set_group_volume(&mut self, _: f32) -> Result<()> {
            Ok(())
        }
        fn set_group_muted(&mut self, _: bool) -> Result<()> {
            Ok(())
        }
        fn set_group_default(&mut self, on: bool) -> Result<()> {
            self.default_calls += 1;
            self.is_default = on;
            Ok(())
        }
    }

    fn id(s: &str) -> DeviceId {
        DeviceId(s.into())
    }

    fn config_with(devices: &[(&str, bool, u32)]) -> Config {
        let mut config = Config {
            enabled: true,
            ..Config::default()
        };
        for (name, selected, delay_ms) in devices {
            config.devices.insert(
                id(name),
                DeviceConfig {
                    name: String::new(),
                    selected: *selected,
                    delay_ms: *delay_ms,
                },
            );
        }
        config
    }

    fn members(fake: &Fake) -> Vec<(String, u32)> {
        let mut m: Vec<_> = fake
            .members
            .iter()
            .map(|m| (m.device.0.clone(), m.delay_ms))
            .collect();
        m.sort();
        m
    }

    #[test]
    fn starts_group_with_selected_connected_devices() {
        let mut fake = Fake {
            outputs: vec!["a".into(), "b".into(), "c".into()],
            ..Fake::default()
        };
        // "gone" is selected but not connected; "c" is connected, not selected.
        let mut config = config_with(&[("a", true, 0), ("b", true, 40), ("c", false, 0), ("gone", true, 5)]);
        let mut state = SyncState::default();

        let (snapshot, error) = sync(&mut fake, &mut config, &mut state).unwrap();

        assert!(error.is_none());
        assert!(snapshot.group.active && snapshot.group.is_default);
        assert_eq!(members(&fake), vec![("a".into(), 0), ("b".into(), 40)]);
        assert_eq!(config.devices[&id("a")].name, "a name");
    }

    #[test]
    fn default_is_claimed_once_not_on_every_poll() {
        let mut fake = Fake {
            outputs: vec!["a".into()],
            ..Fake::default()
        };
        let mut config = config_with(&[("a", true, 0)]);
        let mut state = SyncState::default();

        sync(&mut fake, &mut config, &mut state).unwrap();
        fake.is_default = false; // user picked another output in the system
        sync(&mut fake, &mut config, &mut state).unwrap();

        assert_eq!(fake.default_calls, 1);
        assert!(!fake.is_default);
    }

    #[test]
    fn follows_delay_changes_and_deselection() {
        let mut fake = Fake {
            outputs: vec!["a".into(), "b".into()],
            ..Fake::default()
        };
        let mut config = config_with(&[("a", true, 0), ("b", true, 0)]);
        let mut state = SyncState::default();
        sync(&mut fake, &mut config, &mut state).unwrap();

        config.devices.get_mut(&id("a")).unwrap().delay_ms = 120;
        config.devices.get_mut(&id("b")).unwrap().selected = false;
        sync(&mut fake, &mut config, &mut state).unwrap();

        assert_eq!(members(&fake), vec![("a".into(), 120)]);
    }

    #[test]
    fn drops_member_when_device_disconnects_and_readds_on_return() {
        let mut fake = Fake {
            outputs: vec!["a".into(), "b".into()],
            ..Fake::default()
        };
        let mut config = config_with(&[("a", true, 0), ("b", true, 30)]);
        let mut state = SyncState::default();
        sync(&mut fake, &mut config, &mut state).unwrap();

        fake.outputs.retain(|o| o != "b");
        sync(&mut fake, &mut config, &mut state).unwrap();
        assert_eq!(members(&fake), vec![("a".into(), 0)]);

        fake.outputs.push("b".into());
        sync(&mut fake, &mut config, &mut state).unwrap();
        assert_eq!(members(&fake), vec![("a".into(), 0), ("b".into(), 30)]);
    }

    #[test]
    fn disabling_stops_the_group() {
        let mut fake = Fake {
            outputs: vec!["a".into()],
            ..Fake::default()
        };
        let mut config = config_with(&[("a", true, 0)]);
        let mut state = SyncState::default();
        sync(&mut fake, &mut config, &mut state).unwrap();

        config.enabled = false;
        let (snapshot, _) = sync(&mut fake, &mut config, &mut state).unwrap();

        assert!(!snapshot.group.active);
        assert!(fake.members.is_empty());
    }

    #[test]
    fn disabled_config_never_touches_an_idle_backend() {
        let mut fake = Fake {
            outputs: vec!["a".into()],
            ..Fake::default()
        };
        let mut config = config_with(&[("a", true, 0)]);
        config.enabled = false;

        sync(&mut fake, &mut config, &mut SyncState::default()).unwrap();

        assert!(!fake.active && fake.members.is_empty());
        assert_eq!(fake.default_calls, 0);
    }

    #[test]
    fn reports_member_failure_but_keeps_going() {
        let mut fake = Fake {
            outputs: vec!["a".into()],
            fail_add: true,
            ..Fake::default()
        };
        let mut config = config_with(&[("a", true, 0)]);

        let (snapshot, error) = sync(&mut fake, &mut config, &mut SyncState::default()).unwrap();

        assert_eq!(error.as_deref(), Some("nope"));
        assert!(snapshot.group.active && snapshot.group.is_default);
    }

    #[test]
    fn coalesce_keeps_last_of_overwriting_commands() {
        let out = coalesce(vec![
            Command::SetOutputVolume(id("a"), 0.1),
            Command::SetOutputVolume(id("b"), 0.2),
            Command::SetOutputVolume(id("a"), 0.3),
            Command::SetEnabled(true),
            Command::SetGroupVolume(0.5),
            Command::SetGroupVolume(0.6),
        ]);
        let text = format!("{out:?}");
        assert_eq!(out.len(), 4, "{text}");
        assert!(text.contains("0.3") && text.contains("0.6"));
        assert!(!text.contains("0.1") && !text.contains("0.5"));
    }
}
