//! Linux backend for PipeWire (through its PulseAudio-compatible tools).
//!
//! How it maps onto the backend model:
//!
//! * the **group** is a null sink named `multiout`, created with
//!   `pactl load-module module-null-sink`;
//! * each **member** is one `pw-loopback` child process that copies the
//!   group's monitor to a real sink, with `--delay` providing the
//!   per-device delay;
//! * output volume/mute are the real sink's own volume/mute, and the group
//!   volume is the null sink's volume (its monitor follows it).
//!
//! The loopbacks are children of this process and are told to die with it,
//! so nothing keeps playing behind the user's back if the app goes away.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

use serde::Deserialize;

use super::{
    AudioBackend, BackendError, BackendSnapshot, Capabilities, DeviceId, GroupStatus,
    MemberStatus, OutputDevice, OutputKind, Result,
};

const SINK_NAME: &str = "multiout";
const SINK_DESCRIPTION: &str = "MultiOut";
const PA_VOLUME_NORM: f32 = 65536.0;
const MAX_DELAY_MS: u32 = 2000;

struct Member {
    child: Child,
    delay_ms: u32,
}

pub struct PipeWireBackend {
    /// Module id of the null sink, once we created or adopted it.
    null_module: Option<u32>,
    /// Default sink before we took over, to hand back on stop.
    prev_default: Option<String>,
    members: HashMap<DeviceId, Member>,
}

impl PipeWireBackend {
    pub fn new() -> Result<Self> {
        // Fail early, with a clear message, if the tools are missing or no
        // audio server is running.
        run("pactl", &["info"])?;
        run("pw-loopback", &["--version"])?;
        Ok(Self {
            null_module: None,
            prev_default: None,
            members: HashMap::new(),
        })
    }

    fn kill_members(&mut self) {
        for (_, mut member) in self.members.drain() {
            let _ = member.child.kill();
            let _ = member.child.wait();
        }
    }

    fn restore_default(&mut self) -> Result<()> {
        let Some(prev) = self.prev_default.take() else {
            return Ok(());
        };
        if default_sink()? == SINK_NAME && sink_exists(&prev)? {
            pactl(&["set-default-sink", &prev])?;
        }
        Ok(())
    }
}

impl AudioBackend for PipeWireBackend {
    fn name(&self) -> &'static str {
        "PipeWire"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            per_output_delay: true,
            max_delay_ms: MAX_DELAY_MS,
            per_output_volume: true,
            group_volume: true,
            system_default: true,
        }
    }

    fn snapshot(&mut self) -> Result<BackendSnapshot> {
        // Forget loopbacks that have exited (device vanished, server
        // restarted…) so the controller can start them again.
        self.members
            .retain(|_, m| matches!(m.child.try_wait(), Ok(None)));

        let sinks = parse_sinks(&pactl(&["-f", "json", "list", "sinks"])?)?;
        let default = default_sink()?;

        let mut outputs = Vec::new();
        let mut group = GroupStatus::default();
        for sink in &sinks {
            if sink.name == SINK_NAME {
                group.active = true;
                group.volume = sink.volume();
                group.muted = sink.mute;
                group.is_default = default == SINK_NAME;
            } else {
                outputs.push(OutputDevice {
                    id: DeviceId(sink.name.clone()),
                    name: if sink.description.is_empty() {
                        sink.name.clone()
                    } else {
                        sink.description.clone()
                    },
                    kind: sink.kind(),
                    volume: sink.volume(),
                    muted: sink.mute,
                });
            }
        }

        if !group.active {
            // Our sink is gone (e.g. PipeWire restarted): the loopbacks
            // have nothing to copy from any more.
            self.kill_members();
            self.null_module = None;
        }

        group.members = self
            .members
            .iter()
            .map(|(device, m)| MemberStatus {
                device: device.clone(),
                delay_ms: m.delay_ms,
            })
            .collect();
        group.members.sort_by(|a, b| a.device.cmp(&b.device));

        Ok(BackendSnapshot { outputs, group })
    }

    fn start(&mut self) -> Result<()> {
        if self.null_module.is_none() {
            // Adopt a sink left behind by an earlier run instead of
            // creating a second one.
            self.null_module = find_null_module()?;
        }
        if self.null_module.is_none() {
            let out = pactl(&[
                "load-module",
                "module-null-sink",
                &format!("sink_name={SINK_NAME}"),
                &format!("sink_properties=device.description={SINK_DESCRIPTION}"),
            ])?;
            let id = out.trim().parse::<u32>().map_err(|_| {
                BackendError::Parse(format!("module id expected, got {:?}", out.trim()))
            })?;
            self.null_module = Some(id);
        }
        // The sink shows up a moment after the module loads; anything that
        // targets it (default sink, loopbacks) must wait for that.
        for _ in 0..30 {
            if sink_exists(SINK_NAME)? {
                return Ok(());
            }
            sleep(Duration::from_millis(100));
        }
        Err(BackendError::Parse(
            "the virtual output did not appear".into(),
        ))
    }

    fn stop(&mut self) -> Result<()> {
        self.kill_members();
        let restored = self.restore_default();
        let module = match self.null_module.take() {
            Some(id) => Some(id),
            None => find_null_module()?,
        };
        if let Some(id) = module {
            pactl(&["unload-module", &id.to_string()])?;
        }
        restored
    }

    fn add_member(&mut self, device: &DeviceId, delay_ms: u32) -> Result<()> {
        let delay_ms = delay_ms.min(MAX_DELAY_MS);
        if let Some(existing) = self.members.get_mut(device) {
            let alive = matches!(existing.child.try_wait(), Ok(None));
            if alive && existing.delay_ms == delay_ms {
                return Ok(());
            }
            self.remove_member(device)?;
        }

        let slug: String = device
            .0
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();

        let mut cmd = Command::new("pw-loopback");
        cmd.arg("--name")
            .arg(format!("multiout-{slug}"))
            .arg("--capture")
            .arg(SINK_NAME)
            // Capture what is played *into* the sink, and never let the
            // session manager re-route either end: a loopback that drifted
            // onto the group itself would feed back.
            .arg("--capture-props")
            .arg("{ stream.capture.sink = true node.dont-reconnect = true }")
            .arg("--playback")
            .arg(&device.0)
            .arg("--playback-props")
            .arg("{ node.dont-reconnect = true }")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if delay_ms > 0 {
            cmd.arg("--delay")
                .arg(format!("{:.3}", f64::from(delay_ms) / 1000.0));
        }
        // SAFETY: prctl is async-signal-safe and touches no shared state.
        // It makes the kernel terminate the loopback if we die without
        // cleaning up (crash, SIGKILL).
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let child = cmd.spawn().map_err(|e| tool_error("pw-loopback", e))?;
        self.members
            .insert(device.clone(), Member { child, delay_ms });
        Ok(())
    }

    fn remove_member(&mut self, device: &DeviceId) -> Result<()> {
        if let Some(mut member) = self.members.remove(device) {
            let _ = member.child.kill();
            let _ = member.child.wait();
        }
        Ok(())
    }

    fn set_member_delay(&mut self, device: &DeviceId, delay_ms: u32) -> Result<()> {
        // pw-loopback takes its delay at start-up, so restart it.
        self.add_member(device, delay_ms)
    }

    fn set_output_volume(&mut self, device: &DeviceId, volume: f32) -> Result<()> {
        pactl(&["set-sink-volume", &device.0, &percent(volume)]).map(drop)
    }

    fn set_output_muted(&mut self, device: &DeviceId, muted: bool) -> Result<()> {
        pactl(&["set-sink-mute", &device.0, if muted { "1" } else { "0" }]).map(drop)
    }

    fn set_group_volume(&mut self, volume: f32) -> Result<()> {
        pactl(&["set-sink-volume", SINK_NAME, &percent(volume)]).map(drop)
    }

    fn set_group_muted(&mut self, muted: bool) -> Result<()> {
        pactl(&["set-sink-mute", SINK_NAME, if muted { "1" } else { "0" }]).map(drop)
    }

    fn set_group_default(&mut self, on: bool) -> Result<()> {
        if !on {
            return self.restore_default();
        }
        let current = default_sink()?;
        if current != SINK_NAME {
            if !current.is_empty() {
                self.prev_default = Some(current);
            }
            pactl(&["set-default-sink", SINK_NAME])?;
        }
        Ok(())
    }
}

impl Drop for PipeWireBackend {
    fn drop(&mut self) {
        // Only tear down what this instance set up; a second instance that
        // merely looked (`--list`) must not stop a running one.
        if self.null_module.is_some() || !self.members.is_empty() {
            let _ = self.stop();
        }
    }
}

// ---------------------------------------------------------------------------
// Tool invocation
// ---------------------------------------------------------------------------

fn tool_error(tool: &str, e: std::io::Error) -> BackendError {
    if e.kind() == ErrorKind::NotFound {
        BackendError::MissingTool(tool.to_string())
    } else {
        BackendError::Io(e)
    }
}

fn run(tool: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(tool)
        .args(args)
        // Keep numbers and messages locale-independent so they parse.
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| tool_error(tool, e))?;
    if !out.status.success() {
        return Err(BackendError::Command {
            command: format!("{tool} {}", args.join(" ")),
            message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn pactl(args: &[&str]) -> Result<String> {
    run("pactl", args)
}

fn percent(volume: f32) -> String {
    format!("{}%", (volume.clamp(0.0, 1.0) * 100.0).round() as u32)
}

fn default_sink() -> Result<String> {
    Ok(pactl(&["get-default-sink"])?.trim().to_string())
}

fn sink_exists(name: &str) -> Result<bool> {
    Ok(short_sink_names(&pactl(&["list", "short", "sinks"])?)
        .iter()
        .any(|n| n == name))
}

fn find_null_module() -> Result<Option<u32>> {
    Ok(parse_null_module(&pactl(&["list", "short", "modules"])?))
}

// ---------------------------------------------------------------------------
// Parsing (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PaVolume {
    value: u32,
}

#[derive(Deserialize)]
struct PaSink {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    mute: bool,
    #[serde(default)]
    volume: HashMap<String, PaVolume>,
    #[serde(default)]
    properties: HashMap<String, serde_json::Value>,
}

impl PaSink {
    fn volume(&self) -> f32 {
        if self.volume.is_empty() {
            return 0.0;
        }
        let sum: f32 = self.volume.values().map(|v| v.value as f32).sum();
        (sum / self.volume.len() as f32 / PA_VOLUME_NORM).clamp(0.0, 1.0)
    }

    fn prop(&self, key: &str) -> &str {
        self.properties
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
    }

    fn kind(&self) -> OutputKind {
        let api = self.prop("device.api");
        let bus = self.prop("device.bus");
        let name = self.name.to_ascii_lowercase();
        if api.starts_with("bluez") || name.starts_with("bluez_") {
            OutputKind::Bluetooth
        } else if name.contains("hdmi") || name.contains("displayport") {
            OutputKind::Hdmi
        } else if bus == "usb" {
            OutputKind::Usb
        } else if api == "alsa" && bus == "pci" {
            OutputKind::Internal
        } else if api.is_empty() {
            OutputKind::Virtual
        } else {
            OutputKind::Other
        }
    }
}

fn parse_sinks(json: &str) -> Result<Vec<PaSink>> {
    serde_json::from_str(json).map_err(|e| BackendError::Parse(format!("sink list: {e}")))
}

/// Second column of `pactl list short sinks`.
fn short_sink_names(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.split('\t').nth(1))
        .map(str::to_string)
        .collect()
}

/// Module id of our null sink in `pactl list short modules`, if loaded.
fn parse_null_module(text: &str) -> Option<u32> {
    let wanted = format!("sink_name={SINK_NAME}");
    text.lines().find_map(|line| {
        let mut cols = line.split('\t');
        let id = cols.next()?.trim().parse::<u32>().ok()?;
        let name = cols.next()?;
        let args = cols.next().unwrap_or("");
        (name == "module-null-sink" && args.split_whitespace().any(|a| a == wanted)).then_some(id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINKS: &str = r#"[
      {"index":55,"state":"SUSPENDED","name":"alsa_output.pci-0000_06_00.6.HiFi__Speaker__sink",
       "description":"Ryzen HD Audio Controller Speaker","mute":false,
       "volume":{"front-left":{"value":8520,"value_percent":"13%","db":"-53.16 dB"},
                 "front-right":{"value":8520,"value_percent":"13%","db":"-53.16 dB"}},
       "properties":{"device.api":"alsa","device.bus":"pci","card.profile.device":"0"}},
      {"index":354,"name":"bluez_output.2C_BE_EE_F4_74_E5.1","description":"CMF Buds Pro 2",
       "mute":true,"volume":{"front-left":{"value":32768},"front-right":{"value":65536}},
       "properties":{"device.api":"bluez5"}},
      {"index":393,"name":"multiout","description":"MultiOut","mute":false,
       "volume":{"front-left":{"value":65536},"front-right":{"value":65536}},
       "properties":{}}
    ]"#;

    #[test]
    fn parses_sinks() {
        let sinks = parse_sinks(SINKS).unwrap();
        assert_eq!(sinks.len(), 3);

        assert_eq!(sinks[0].kind(), OutputKind::Internal);
        assert!((sinks[0].volume() - 0.13).abs() < 0.001);
        assert!(!sinks[0].mute);

        assert_eq!(sinks[1].description, "CMF Buds Pro 2");
        assert_eq!(sinks[1].kind(), OutputKind::Bluetooth);
        assert!((sinks[1].volume() - 0.75).abs() < 0.001);
        assert!(sinks[1].mute);

        assert_eq!(sinks[2].kind(), OutputKind::Virtual);
        assert_eq!(sinks[2].volume(), 1.0);
    }

    #[test]
    fn rejects_garbage_sink_list() {
        assert!(parse_sinks("not json").is_err());
    }

    #[test]
    fn finds_our_null_sink_module() {
        let text = "1\tlibpipewire-module-rt\t{ nice.level = -11 }\n\
                    536870916\tmodule-combine-sink\tsink_name=both_bt slaves=a,b\n\
                    536870917\tmodule-null-sink\tsink_name=multiout_probe\n\
                    536870918\tmodule-null-sink\tsink_name=multiout sink_properties=device.description=MultiOut\n";
        assert_eq!(parse_null_module(text), Some(536870918));
        assert_eq!(parse_null_module("1\tmodule-null-sink\tsink_name=other\n"), None);
        assert_eq!(parse_null_module(""), None);
    }

    #[test]
    fn reads_short_sink_names() {
        let text = "55\talsa_output.pci\tPipeWire\ts32le 2ch 48000Hz\tSUSPENDED\n\
                    393\tmultiout\tPipeWire\tfloat32le 2ch 48000Hz\tRUNNING\n";
        assert_eq!(short_sink_names(text), vec!["alsa_output.pci", "multiout"]);
    }

    #[test]
    fn formats_percent() {
        assert_eq!(percent(0.0), "0%");
        assert_eq!(percent(0.654), "65%");
        assert_eq!(percent(7.0), "100%");
    }
}
