//! The window. Draws snapshots from the controller and sends it commands;
//! knows nothing about the OS.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::backend::{AudioBackend, DeviceId, OutputKind};
use crate::config::Config;
use crate::controller::{Command, Controller, Snapshot};

/// After a local edit, ignore incoming snapshots this long so a slider is
/// not yanked back by a state that predates the edit.
const HOLD: Duration = Duration::from_millis(400);
const LABEL_WIDTH: f32 = 58.0;

pub fn run(backend: Box<dyn AudioBackend>, config: Config) -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("MultiOut")
        // Matches `multiout.desktop`, which is how Wayland finds the icon.
        .with_app_id("multiout")
        .with_inner_size([480.0, 620.0])
        .with_min_inner_size([400.0, 320.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/multiout.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "MultiOut",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let controller = Controller::spawn(backend, config, move || ctx.request_repaint());
            // Ctrl+C / `kill` / logout: remove the virtual output and give
            // the default back before exiting, same as closing the window.
            let stopper = controller.stopper();
            let _ = ctrlc::set_handler(move || {
                stopper.stop_and_wait(Duration::from_secs(5));
                std::process::exit(0);
            });
            Ok(Box::new(App {
                controller,
                snapshot: None,
                incoming: None,
                hold_until: Instant::now(),
                delay_edit: HashMap::new(),
            }))
        }),
    )
}

struct App {
    controller: Controller,
    /// What is on screen (with local edits applied optimistically).
    snapshot: Option<Snapshot>,
    /// Newest snapshot from the controller, waiting out the hold.
    incoming: Option<Snapshot>,
    hold_until: Instant,
    /// Delay values being dragged, applied when the drag ends (changing a
    /// delay restarts that device's stream, so not on every pixel).
    delay_edit: HashMap<DeviceId, u32>,
}

/// One device card: a connected output, or a selected one that is away.
struct Row {
    id: DeviceId,
    name: String,
    kind: Option<OutputKind>,
    connected: bool,
    selected: bool,
    playing: bool,
    delay_ms: u32,
    volume: f32,
    muted: bool,
}

fn rows(snapshot: &Snapshot) -> Vec<Row> {
    let mut rows: Vec<Row> = snapshot
        .outputs
        .iter()
        .map(|output| {
            let saved = snapshot.config.devices.get(&output.id);
            Row {
                id: output.id.clone(),
                name: output.name.clone(),
                kind: Some(output.kind),
                connected: true,
                selected: saved.is_some_and(|d| d.selected),
                playing: snapshot.group.members.iter().any(|m| m.device == output.id),
                delay_ms: saved.map_or(0, |d| d.delay_ms),
                volume: output.volume,
                muted: output.muted,
            }
        })
        .collect();
    for (id, saved) in &snapshot.config.devices {
        if saved.selected && !rows.iter().any(|r| &r.id == id) {
            rows.push(Row {
                id: id.clone(),
                name: if saved.name.is_empty() {
                    id.0.clone()
                } else {
                    saved.name.clone()
                },
                kind: None,
                connected: false,
                selected: true,
                playing: false,
                delay_ms: saved.delay_ms,
                volume: 0.0,
                muted: false,
            });
        }
    }
    rows
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(snapshot) = self.controller.latest() {
            self.incoming = Some(snapshot);
        }
        if self.incoming.is_some() {
            let now = Instant::now();
            if self.snapshot.is_none() || now >= self.hold_until {
                self.snapshot = self.incoming.take();
            } else {
                ctx.request_repaint_after(self.hold_until - now);
            }
        }

        let Some(snapshot) = self.snapshot.clone() else {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.centered_and_justified(|ui| ui.spinner());
            });
            return;
        };

        let mut commands = Vec::new();

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(2.0);
            if let Some(error) = &snapshot.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.weak(format!("Audio system: {}", snapshot.backend_name));
            ui.add_space(2.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| self.body(ui, &snapshot, &mut commands));
        });

        if !commands.is_empty() {
            self.hold_until = Instant::now() + HOLD;
            if let Some(shown) = self.snapshot.as_mut() {
                for command in &commands {
                    apply_locally(shown, command);
                }
            }
            for command in commands {
                self.controller.send(command);
            }
        }
    }
}

impl App {
    fn body(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot, commands: &mut Vec<Command>) {
        let config = &snapshot.config;
        let caps = snapshot.caps;
        let rows = rows(snapshot);

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let mut on = config.enabled;
            if toggle(ui, &mut on).changed() {
                commands.push(Command::SetEnabled(on));
            }
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.heading("Play on several outputs");
                let playing = snapshot.group.members.len();
                ui.weak(if !config.enabled {
                    "Off".to_string()
                } else if playing == 0 {
                    "On — tick the outputs to play on".to_string()
                } else if playing == 1 {
                    "On — playing on 1 output".to_string()
                } else {
                    format!("On — playing on {playing} outputs")
                });
            });
        });
        ui.add_space(10.0);

        ui.add_enabled_ui(config.enabled, |ui| {
            if caps.group_volume {
                let (volume, muted) =
                    volume_row(ui, "Master", snapshot.group.volume, snapshot.group.muted);
                if let Some(volume) = volume {
                    commands.push(Command::SetGroupVolume(volume));
                }
                if let Some(muted) = muted {
                    commands.push(Command::SetGroupMuted(muted));
                }
            }
        });
        if caps.system_default {
            let mut make_default = config.make_default;
            if ui
                .checkbox(&mut make_default, "Send all system sound here while on")
                .changed()
            {
                commands.push(Command::SetMakeDefault(make_default));
            }
        }

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);
        ui.strong("Outputs");
        ui.add_space(4.0);

        if rows.is_empty() {
            ui.weak("No audio outputs found.");
        }
        for row in &rows {
            self.device_card(ui, snapshot, row, commands);
            ui.add_space(6.0);
        }
    }

    fn device_card(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        row: &Row,
        commands: &mut Vec<Command>,
    ) {
        let caps = snapshot.caps;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                let mut selected = row.selected;
                let title = egui::RichText::new(&row.name).strong();
                if ui.checkbox(&mut selected, title).changed() {
                    commands.push(Command::SetSelected(row.id.clone(), selected));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let status = if !row.connected {
                        "Not connected"
                    } else if row.playing {
                        "Playing"
                    } else if row.selected && snapshot.config.enabled {
                        "Starting…"
                    } else {
                        row.kind.map_or("", OutputKind::label)
                    };
                    ui.weak(status);
                });
            });

            if !row.connected {
                return;
            }

            if caps.per_output_volume {
                let (volume, muted) = volume_row(ui, "Volume", row.volume, row.muted);
                if let Some(volume) = volume {
                    commands.push(Command::SetOutputVolume(row.id.clone(), volume));
                }
                if let Some(muted) = muted {
                    commands.push(Command::SetOutputMuted(row.id.clone(), muted));
                }
            }

            if caps.per_output_delay && row.selected {
                ui.horizontal(|ui| {
                    label_cell(ui, "Delay");
                    let mut delay = self
                        .delay_edit
                        .get(&row.id)
                        .copied()
                        .unwrap_or(row.delay_ms);
                    ui.spacing_mut().slider_width = (ui.available_width() - 130.0).max(80.0);
                    let response = ui
                        .add(
                            egui::Slider::new(&mut delay, 0..=caps.max_delay_ms)
                                .suffix(" ms")
                                .clamping(egui::SliderClamping::Always),
                        )
                        .on_hover_text(
                            "Hold this output back so it lines up with a slower one. \
                             Applied when you let go.",
                        );
                    if response.changed() {
                        self.delay_edit.insert(row.id.clone(), delay);
                    }
                    let finished = response.drag_stopped()
                        || response.lost_focus()
                        || (response.changed() && !response.dragged());
                    if finished {
                        if let Some(delay) = self.delay_edit.remove(&row.id) {
                            if delay != row.delay_ms {
                                commands.push(Command::SetDelay(row.id.clone(), delay));
                            }
                        }
                    }
                });
            }
        });
    }
}

/// Mirror a command onto the displayed snapshot so the UI reacts at once;
/// the controller's next snapshot replaces it with the real state.
fn apply_locally(snapshot: &mut Snapshot, command: &Command) {
    match command {
        Command::SetEnabled(on) => snapshot.config.enabled = *on,
        Command::SetMakeDefault(on) => snapshot.config.make_default = *on,
        Command::SetSelected(device, on) => {
            snapshot
                .config
                .devices
                .entry(device.clone())
                .or_default()
                .selected = *on;
        }
        Command::SetDelay(device, ms) => {
            snapshot
                .config
                .devices
                .entry(device.clone())
                .or_default()
                .delay_ms = *ms;
        }
        Command::SetOutputVolume(device, volume) => {
            if let Some(output) = snapshot.outputs.iter_mut().find(|o| &o.id == device) {
                output.volume = *volume;
            }
        }
        Command::SetOutputMuted(device, muted) => {
            if let Some(output) = snapshot.outputs.iter_mut().find(|o| &o.id == device) {
                output.muted = *muted;
            }
        }
        Command::SetGroupVolume(volume) => snapshot.group.volume = *volume,
        Command::SetGroupMuted(muted) => snapshot.group.muted = *muted,
        Command::Refresh | Command::Shutdown => {}
    }
}

fn label_cell(ui: &mut egui::Ui, text: &str) {
    let height = ui.spacing().interact_size.y;
    ui.allocate_ui_with_layout(
        egui::vec2(LABEL_WIDTH, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(LABEL_WIDTH);
            ui.label(text);
        },
    );
}

/// "Label [====slider====] 65% [Mute]". Returns what the user changed.
fn volume_row(
    ui: &mut egui::Ui,
    label: &str,
    volume: f32,
    muted: bool,
) -> (Option<f32>, Option<bool>) {
    let mut new_volume = None;
    let mut new_muted = None;
    ui.horizontal(|ui| {
        label_cell(ui, label);
        let mut percent = (volume * 100.0).round();
        ui.spacing_mut().slider_width = (ui.available_width() - 130.0).max(80.0);
        let slider = egui::Slider::new(&mut percent, 0.0..=100.0)
            .suffix("%")
            .fixed_decimals(0)
            .clamping(egui::SliderClamping::Always);
        if ui.add(slider).changed() {
            new_volume = Some(percent / 100.0);
        }
        let mut is_muted = muted;
        if ui.toggle_value(&mut is_muted, "Mute").changed() {
            new_muted = Some(is_muted);
        }
    });
    (new_volume, new_muted)
}

/// An on/off switch.
fn toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = ui.spacing().interact_size.y * egui::vec2(2.2, 1.2);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, *on, "Play on several outputs")
    });
    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
        let visuals = ui.style().interact_selectable(&response, *on);
        let rect = rect.expand(visuals.expansion);
        let radius = 0.5 * rect.height();
        ui.painter().rect_filled(rect, radius, visuals.bg_fill);
        let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        ui.painter().circle_filled(
            egui::pos2(knob_x, rect.center().y),
            0.75 * radius,
            visuals.fg_stroke.color,
        );
    }
    response
}
