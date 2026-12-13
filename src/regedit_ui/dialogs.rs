//! Dialogs for every change. A dialog stays open until the change succeeded.
use super::{Regedit, Task};
use crate::{
    regedit::{
        self, Change, Location,
        data::{self, Draft},
        title,
    },
    registry::native::Value,
    ui::*,
};
use eframe::egui::{self, RichText};
use std::path::PathBuf;

pub enum Form {
    NewKey {
        parent: Location,
        name: String,
    },
    RenameKey {
        key: Location,
        name: String,
    },
    DeleteKey(Location),
    Value {
        key: Location,
        /// `None` creates the value.
        before: Option<Value>,
        name: String,
        kind: u32,
        draft: Draft,
        /// The default value has no name to enter.
        default: bool,
    },
    RenameValue {
        key: Location,
        value: Value,
        name: String,
    },
    DeleteValue {
        key: Location,
        value: Value,
    },
    Import(PathBuf),
}

impl Form {
    pub fn new_key(parent: Location) -> Self {
        let name = String::new();
        Self::NewKey { parent, name }
    }

    pub fn new_value(key: Location, kind: u32, default: bool) -> Self {
        Self::Value {
            key,
            before: None,
            name: String::new(),
            kind,
            draft: Draft::empty(kind),
            default,
        }
    }

    pub fn rename_key(key: Location) -> Self {
        let name = key.name().to_owned();
        Self::RenameKey { key, name }
    }

    /// `None` when nothing would change.
    fn change(&self) -> Result<Option<Change>, String> {
        Ok(match self {
            Self::NewKey { parent, name } => Some(Change::CreateKey {
                parent: parent.clone(),
                name: name.clone(),
            }),
            Self::RenameKey { key, name } => (key.name() != name).then(|| Change::RenameKey {
                key: key.clone(),
                name: name.clone(),
            }),
            Self::DeleteKey(key) => Some(Change::DeleteKey(key.clone())),
            Self::Value {
                key,
                before,
                name,
                kind,
                draft,
                default,
            } => {
                if name.is_empty() && !default {
                    return Err("Enter a name.".into());
                }
                let unchanged = |before: &Value| Draft::new(before).as_ref() == Some(draft);
                if before.as_ref().is_some_and(unchanged) {
                    return Ok(None);
                }
                let after = Value {
                    name: name.clone(),
                    kind: *kind,
                    data: draft.encode()?,
                };
                (before.as_ref() != Some(&after)).then(|| Change::SetValue {
                    key: key.clone(),
                    before: before.clone(),
                    after,
                })
            }
            Self::RenameValue { key, value, name } => {
                (value.name != *name).then(|| Change::RenameValue {
                    key: key.clone(),
                    value: value.clone(),
                    name: name.clone(),
                })
            }
            Self::DeleteValue { key, value } => Some(Change::DeleteValue {
                key: key.clone(),
                value: value.clone(),
            }),
            Self::Import(_) => None,
        })
    }
}

pub struct Dialog {
    form: Form,
    pub error: Option<String>,
    /// The first input takes the keyboard once.
    fresh: bool,
}

impl Dialog {
    pub fn new(form: Form) -> Self {
        Self {
            form,
            error: None,
            fresh: true,
        }
    }
}

impl Regedit {
    pub(super) fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let busy = self.task.is_some();
        let modal = crate::ui::dialog(ctx, "registry_dialog", 520.0, |ui| {
            let mut entered = false;
            let (accept, color) = ui
                .add_enabled_ui(!busy, |ui| {
                    contents(ui, &mut dialog.form, &mut dialog.fresh, &mut entered)
                })
                .inner;
            if let Some(error) = &dialog.error {
                ui.add_space(8.0);
                ui.label(RichText::new(error).color(WARNING));
            }
            ui.add_space(14.0);
            if busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    caption(ui, "Working…");
                });
                return None;
            }
            dialog_buttons(ui, accept, color).or(entered.then_some(true))
        });
        let close = modal.should_close() && !busy;
        match modal.inner {
            Some(true) => self.accept_dialog(),
            Some(false) => self.dialog = None,
            None if close => self.dialog = None,
            None => {}
        }
    }

    fn accept_dialog(&mut self) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        dialog.error = None;
        if let Form::Import(file) = &dialog.form {
            let file = file.clone();
            self.start(move || regedit::import(&file).map(|()| Task::Imported));
            return;
        }
        match dialog.form.change() {
            Ok(Some(change)) => self.change(change),
            Ok(None) => self.dialog = None,
            Err(error) => dialog.error = Some(error),
        }
    }
}

/// Returns the label and color of the button that accepts.
fn contents(
    ui: &mut egui::Ui,
    form: &mut Form,
    fresh: &mut bool,
    entered: &mut bool,
) -> (&'static str, egui::Color32) {
    let heading = |ui: &mut egui::Ui, text: String| {
        ui.add(egui::Label::new(RichText::new(text).size(23.0)).wrap());
    };
    let place = |ui: &mut egui::Ui, key: &Location| {
        let path = RichText::new(key.to_string()).size(12.0).color(MUTED);
        ui.add(egui::Label::new(path).wrap());
        ui.add_space(12.0);
    };
    let mut line = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
        let input = text_input(ui, text, hint, ui.available_width());
        if std::mem::take(fresh) {
            input.request_focus();
        }
        *entered |= input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    };
    let note = |ui: &mut egui::Ui, text: &str| {
        ui.label(RichText::new(text).size(13.0).color(TEXT_2));
    };
    match form {
        Form::NewKey { parent, name } => {
            heading(ui, "New key".into());
            place(ui, parent);
            line(ui, name, "Name");
            ("Create", ACCENT)
        }
        Form::RenameKey { key, name } => {
            heading(ui, "Rename key".into());
            place(ui, key);
            line(ui, name, "Name");
            ui.add_space(8.0);
            note(ui, "Programs that look for the old name will not find it.");
            ("Rename", ACCENT)
        }
        Form::DeleteKey(key) => {
            heading(ui, format!("Delete {}?", key.name()));
            place(ui, key);
            note(
                ui,
                "This deletes the key with all values and keys inside it. Windows or an app may \
                 stop working if it needs them. A backup is saved first.",
            );
            ("Delete", DANGER)
        }
        Form::Value {
            key,
            before,
            name,
            kind,
            draft,
            default,
        } => {
            if before.is_some() || *default {
                heading(ui, title(name).to_owned());
            } else {
                heading(ui, "New value".into());
            }
            place(ui, key);
            if before.is_none() {
                if !*default {
                    line(ui, name, "Name");
                    ui.add_space(8.0);
                }
                let old = *kind;
                egui::ComboBox::from_id_salt("registry_kind")
                    .width(220.0)
                    .selected_text(data::kind_label(*kind))
                    .show_ui(ui, |ui| {
                        for option in data::KINDS {
                            ui.selectable_value(kind, option, data::kind_label(option))
                                .on_hover_text(data::kind_name(option));
                        }
                    });
                if *kind != old {
                    *draft = Draft::empty(*kind);
                }
            } else {
                let kind = format!("{} · {}", data::kind_label(*kind), data::kind_name(*kind));
                caption(ui, &kind);
            }
            ui.add_space(8.0);
            match draft {
                Draft::Text(text) if !text.contains(['\n', '\r']) => line(ui, text, "Text"),
                Draft::Text(text) => lines(ui, text, false),
                Draft::Lines(text) => {
                    caption(ui, "One text per line");
                    lines(ui, text, false);
                }
                Draft::Number { .. } => number(ui, draft, &mut line),
                Draft::Bytes(text) => {
                    let damaged = data::KINDS.contains(kind) && *kind != data::KINDS[5];
                    caption(
                        ui,
                        if damaged {
                            "The data does not fit its type, so it is shown as bytes"
                        } else {
                            "Bytes as two digits each, 0–9 and a–f"
                        },
                    );
                    lines(ui, text, true);
                }
            }
            let accept = if before.is_some() { "Save" } else { "Create" };
            (accept, ACCENT)
        }
        Form::RenameValue { key, name, .. } => {
            heading(ui, "Rename value".into());
            place(ui, key);
            line(ui, name, "Name");
            ("Rename", ACCENT)
        }
        Form::DeleteValue { key, value } => {
            heading(ui, format!("Delete {}?", title(&value.name)));
            place(ui, key);
            let shown = RichText::new(data::preview(value)).monospace();
            ui.add(egui::Label::new(shown).wrap());
            ui.add_space(8.0);
            note(ui, "You can undo this until your next change.");
            ("Delete", DANGER)
        }
        Form::Import(file) => {
            heading(ui, "Import this file?".into());
            let path = RichText::new(file.display().to_string()).size(12.0);
            ui.add(egui::Label::new(path.color(MUTED)).wrap());
            ui.add_space(12.0);
            note(
                ui,
                "It can add, replace and delete any key or value, and this cannot be undone. \
                 Import only files that you trust.",
            );
            ("Import", DANGER)
        }
    }
}

fn number(
    ui: &mut egui::Ui,
    draft: &mut Draft,
    line: &mut impl FnMut(&mut egui::Ui, &mut String, &str),
) {
    let Draft::Number { text, hex, .. } = draft else {
        return;
    };
    let mut on = *hex;
    line(ui, text, "Number");
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (value, label) in [(true, "Hexadecimal"), (false, "Decimal")] {
            if tab(ui, on == value, label).clicked() {
                on = value;
            }
        }
    });
    draft.set_hex(on);
}

fn lines(ui: &mut egui::Ui, text: &mut String, monospace: bool) {
    let height = (ui.ctx().content_rect().height() * 0.35).clamp(100.0, 280.0);
    input_frame().show(ui, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("registry_lines")
            .max_height(height)
            .show(ui, |ui| {
                let input = egui::TextEdit::multiline(text)
                    .desired_width(f32::INFINITY)
                    .desired_rows(6)
                    .frame(false);
                ui.add(if monospace {
                    input.font(egui::TextStyle::Monospace)
                } else {
                    input
                });
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_without_a_change_does_nothing() {
        let key = Location::parse(r"HKCU\a").unwrap();
        // The text lacks its terminator, which saving must not add on its own.
        let before = Value {
            name: "a".into(),
            kind: data::KINDS[0],
            data: vec![65, 0],
        };
        let form = |text: &str| Form::Value {
            key: key.clone(),
            before: Some(before.clone()),
            name: "a".into(),
            kind: before.kind,
            draft: Draft::Text(text.into()),
            default: false,
        };
        assert_eq!(form("A").change(), Ok(None));
        let Ok(Some(Change::SetValue { after, .. })) = form("B").change() else {
            panic!("expected a change");
        };
        assert_eq!(after.data, [66, 0, 0, 0]);
        assert_eq!(Form::rename_key(key.clone()).change(), Ok(None));
        let unnamed = Form::new_value(key.clone(), before.kind, false).change();
        assert!(unnamed.is_err());
        let default = Form::new_value(key, before.kind, true).change();
        assert!(matches!(default, Ok(Some(_))));
    }
}
