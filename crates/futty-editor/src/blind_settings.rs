use eframe::egui::{self, Event, Key, PointerButton};
use futty_runtime::ActionState;
use serde::{Deserialize, Serialize};

use crate::{
    blind_fps::{ICE, INK, MUTED, PAPER},
    input::{Binding, InputSettings},
};

const STORAGE: &str = "blind-fps.settings.v1";

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Control {
    Forward,
    Back,
    Left,
    Right,
    Cane,
    Fire,
    FireAlt,
    Reload,
    Ping,
    Echo,
    Center,
}

use Control::*;

const CONTROLS: [(Control, &str, Binding); 11] = [
    (Forward, "Move forward", Binding::Key(Key::W)),
    (Back, "Move backward", Binding::Key(Key::S)),
    (Left, "Strafe left", Binding::Key(Key::A)),
    (Right, "Strafe right", Binding::Key(Key::D)),
    (Cane, "Tap cane", Binding::Key(Key::Q)),
    (Fire, "Fire", Binding::Mouse(PointerButton::Primary)),
    (FireAlt, "Fire (alternate)", Binding::Key(Key::Space)),
    (Reload, "Reload", Binding::Key(Key::R)),
    (Ping, "Ping objective", Binding::Key(Key::G)),
    (Echo, "Replay last echo", Binding::Key(Key::H)),
    (Center, "Center aim", Binding::Key(Key::C)),
];

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct BlindSettings {
    bindings: [Binding; CONTROLS.len()],
    sensitivity: f32,
    master: f32,
    effects: f32,
    menu: f32,
}

impl Default for BlindSettings {
    fn default() -> Self {
        Self {
            bindings: CONTROLS.map(|(_, _, binding)| binding),
            sensitivity: 1.0,
            master: 100.0,
            effects: 100.0,
            menu: 100.0,
        }
    }
}

impl BlindSettings {
    pub(crate) fn load(storage: Option<&dyn eframe::Storage>) -> Self {
        storage
            .and_then(|storage| eframe::get_value::<Self>(storage, STORAGE))
            .filter(|value| {
                (0.1..=4.0).contains(&value.sensitivity)
                    && [value.master, value.effects, value.menu]
                        .iter()
                        .all(|v| (0.0..=100.0).contains(v))
            })
            .unwrap_or_default()
    }

    pub(crate) fn save(self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, STORAGE, &self);
    }

    pub(crate) fn effects_gain(self) -> f32 {
        self.master * self.effects / 10_000.0
    }

    pub(crate) fn menu_gain(self) -> f32 {
        self.master * self.menu / 10_000.0
    }

    pub(crate) fn input(self) -> InputSettings {
        InputSettings::default().with_sensitivity(self.sensitivity)
    }

    pub(crate) fn label(self, action: Control) -> &'static str {
        self.bindings[action as usize].label()
    }

    pub(crate) fn read(
        self,
        action: Control,
        input: &egui::InputState,
        mouse: bool,
    ) -> ActionState {
        self.bindings[action as usize].read(input, mouse)
    }

    pub(crate) fn shortcuts(self) -> [(String, &'static str); 8] {
        [
            (
                format!(
                    "{} / {} / {} / {}",
                    self.label(Forward),
                    self.label(Left),
                    self.label(Back),
                    self.label(Right)
                ),
                "Move",
            ),
            (
                format!("Mouse / arrows · {}", self.label(Center)),
                "Aim / center",
            ),
            (self.label(Cane).into(), "Tap cane"),
            (
                format!(
                    "{} / {} · {}",
                    self.label(Fire),
                    self.label(FireAlt),
                    self.label(Reload)
                ),
                "Fire · reload",
            ),
            (
                format!("{} / {}", self.label(Ping), self.label(Echo)),
                "Ping objective / replay echo",
            ),
            ("F3 / F5".into(), "Toggle silhouettes / ripples"),
            ("F10".into(), "Settings"),
            ("Esc / F6".into(), "Release mouse / return to menu"),
        ]
    }

    fn assign(&mut self, action: Control, binding: Binding) -> Result<(), &'static str> {
        if matches!(
            binding,
            Binding::Key(
                Key::Escape
                    | Key::F1
                    | Key::F3
                    | Key::F5
                    | Key::F6
                    | Key::F10
                    | Key::ArrowUp
                    | Key::ArrowDown
                    | Key::ArrowLeft
                    | Key::ArrowRight
            )
        ) {
            return Err("That key is reserved for aiming or game shortcuts.");
        }
        if CONTROLS
            .iter()
            .any(|&(other, _, _)| other != action && self.bindings[other as usize] == binding)
        {
            return Err("Already assigned to another action.");
        }
        self.bindings[action as usize] = binding;
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct SettingsPanel {
    pub(crate) open: bool,
    capture: Option<Control>,
    notice: Option<&'static str>,
}

impl SettingsPanel {
    pub(crate) fn shortcut(&mut self, ctx: &egui::Context) {
        let (escape, settings) =
            ctx.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::F10)));
        if self.open && escape {
            if self.capture.take().is_none() {
                self.open = false;
            }
            self.notice = None;
        } else if settings && self.capture.is_none() {
            self.open = !self.open;
        }
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context, values: &mut BlindSettings) -> bool {
        if !self.open {
            self.capture = None;
            self.notice = None;
            return false;
        }
        let previous = *values;
        if let Some(action) = self.capture {
            let binding = ctx.input(|input| {
                input.events.iter().find_map(|event| match event {
                    Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        ..
                    } => Some(Binding::Key(*key)),
                    _ => None,
                })
            });
            if let Some(binding) = binding {
                self.notice = values.assign(action, binding).err();
                if self.notice.is_none() {
                    self.capture = None;
                }
            }
        }
        let screen = ctx.content_rect();
        let mut close = false;
        egui::Window::new("Settings")
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_width(380.0)
            .max_width((screen.width() - 28.0).min(450.0))
            .collapsible(false)
            .resizable(false)
            .frame(egui::Frame::window(&ctx.global_style()).fill(INK))
            .show(ctx, |ui| {
                let height = (screen.height() - 115.0).max(92.0);
                egui::ScrollArea::vertical()
                    .max_height(height)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new("CONTROLS").monospace().color(ICE));
                        ui.add(
                            egui::Slider::new(&mut values.sensitivity, 0.1..=4.0)
                                .step_by(0.05)
                                .fixed_decimals(2)
                                .suffix("×")
                                .text("Mouse sensitivity"),
                        );
                        egui::Grid::new("blind-fps-bindings")
                            .spacing([16.0, 5.0])
                            .show(ui, |ui| {
                                for (action, name, _) in CONTROLS {
                                    ui.label(egui::RichText::new(name).color(PAPER));
                                    let binding = if self.capture == Some(action) {
                                        "Press a key…"
                                    } else {
                                        values.label(action)
                                    };
                                    let field =
                                        ui.add_sized([126.0, 22.0], egui::Button::new(binding));
                                    let mouse = (self.capture == Some(action))
                                        .then(|| {
                                            ui.input(|input| {
                                                input.events.iter().find_map(|event| match event {
                                                    Event::PointerButton {
                                                        pos,
                                                        button,
                                                        pressed: false,
                                                        ..
                                                    } if field.rect.contains(*pos) => {
                                                        Some(Binding::Mouse(*button))
                                                    }
                                                    _ => None,
                                                })
                                            })
                                        })
                                        .flatten();
                                    if let Some(binding) = mouse {
                                        self.notice = values.assign(action, binding).err();
                                        if self.notice.is_none() {
                                            self.capture = None;
                                        }
                                    } else if field.clicked() {
                                        self.capture = Some(action);
                                        self.notice = None;
                                    }
                                    ui.end_row();
                                }
                            });
                        if let Some(notice) = self.notice {
                            ui.colored_label(ICE, notice);
                        } else if self.capture.is_some() {
                            ui.colored_label(MUTED, "Press a key or click the field. Esc cancels.");
                        }
                        ui.add_space(10.0);
                        ui.separator();
                        ui.label(egui::RichText::new("AUDIO").monospace().color(ICE));
                        for (name, volume) in [
                            ("Master volume", &mut values.master),
                            ("Game effects", &mut values.effects),
                            ("Menu effects", &mut values.menu),
                        ] {
                            ui.add(
                                egui::Slider::new(volume, 0.0..=100.0)
                                    .integer()
                                    .suffix("%")
                                    .text(name),
                            );
                        }
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    close = ui.button("Done").clicked();
                    if ui.button("Restore defaults").clicked() {
                        *values = BlindSettings::default();
                        self.capture = None;
                        self.notice = None;
                    }
                });
            });
        if close {
            self.open = false;
            self.capture = None;
            self.notice = None;
        }
        *values != previous
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebinding_preserves_reserved_shortcuts_and_persists_volume_and_sensitivity() {
        let mut values = BlindSettings::default();
        assert!(values.assign(Cane, Binding::Key(Key::F6)).is_err());
        assert!(values.assign(Cane, Binding::Key(Key::W)).is_err());
        values.assign(Cane, Binding::Key(Key::T)).unwrap();
        values.sensitivity = 1.75;
        values.master = 50.0;
        values.effects = 25.0;
        values.menu = 0.0;
        let loaded: BlindSettings = ron::from_str(&ron::to_string(&values).unwrap()).unwrap();
        assert!(loaded == values);
        assert_eq!(loaded.label(Cane), "T");
        assert_eq!(loaded.effects_gain(), 0.125);
        assert_eq!(loaded.menu_gain(), 0.0);
    }
}
