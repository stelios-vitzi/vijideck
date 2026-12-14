use crate::{
    table::{Col, Sort, Table, compare_text},
    ui::*,
};
use eframe::egui::{self, RichText};
use egui_extras::Column;
use std::{
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Images,
    Volumes,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Images => "images",
            Self::Volumes => "volumes",
        }
    }

    fn fields(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Images => &[
                ("Repository", "Repository"),
                ("Tag", "Tag"),
                ("ID", "Image ID"),
                ("CreatedAt", "Created"),
                ("Size", "Size"),
            ],
            Self::Volumes => &[
                ("Name", "Name"),
                ("Driver", "Driver"),
                ("Scope", "Scope"),
                ("Mountpoint", "Mount point"),
            ],
        }
    }

    fn args(self) -> Vec<String> {
        let mut args = match self {
            Self::Images => vec!["image", "ls", "--all", "--no-trunc"],
            Self::Volumes => vec!["volume", "ls"],
        };
        args.extend(["--format", "{{json .}}"]);
        args.into_iter().map(str::to_owned).collect()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Resource {
    cells: Vec<String>,
    search: String,
}

fn parse(kind: Kind, text: &str) -> Result<Vec<Resource>, String> {
    let mut rows: Vec<_> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line)
                .map_err(|error| format!("Invalid Docker {} response: {error}", kind.label()))?;
            let cells: Result<Vec<_>, _> = kind
                .fields()
                .iter()
                .map(|(key, _)| match value[*key].as_str() {
                    Some(text) => Ok(if text.is_empty() {
                        "—".into()
                    } else {
                        text.to_owned()
                    }),
                    None => Err(format!("Docker {} response is missing {key}", kind.label())),
                })
                .collect();
            let cells = cells?;
            let search = cells.join(" ").to_lowercase();
            Ok(Resource { cells, search })
        })
        .collect::<Result<_, String>>()?;
    rows.sort_by(|a, b| a.cells.cmp(&b.cells));
    Ok(rows)
}

/// Bytes in a size as Docker prints it, such as `1.2GB`.
fn size(text: &str) -> f64 {
    let unit = text.find(|c: char| c.is_ascii_alphabetic());
    let (number, unit) = text.split_at(unit.unwrap_or(text.len()));
    let factor = match unit.to_ascii_lowercase().as_str() {
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        _ => 1.0,
    };
    number.trim().parse().map_or(-1.0, |n: f64| n * factor)
}

pub struct Resources {
    kind: Kind,
    rows: Vec<Resource>,
    rx: Option<Receiver<Result<Vec<Resource>, String>>>,
    loaded: bool,
    last_scan: Instant,
    query: String,
    /// By position in the kind's fields.
    sort: Sort<usize>,
    auto: bool,
    error: Option<String>,
}

impl Resources {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            rows: Vec::new(),
            rx: None,
            loaded: false,
            last_scan: Instant::now(),
            query: String::new(),
            sort: Sort::default(),
            auto: true,
            error: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture(kind: Kind, text: &str) -> Self {
        let mut list = Self::new(kind);
        list.rows = parse(kind, text).unwrap();
        list.loaded = true;
        list.auto = false;
        list
    }

    pub fn refresh(&mut self, ctx: &egui::Context) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let kind = self.kind;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result =
                crate::docker::client::docker(&kind.args()).and_then(|text| parse(kind, &text));
            tx.send(result).ok();
            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        if let Some(result) = self.rx.as_ref().and_then(crate::worker::poll) {
            self.rx = None;
            self.loaded = true;
            self.last_scan = Instant::now();
            match result {
                Ok(rows) => {
                    self.rows = rows;
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
        }
        if !self.loaded || self.auto && self.last_scan.elapsed() >= Duration::from_secs(3) {
            self.refresh(ctx);
        }
        if self.auto {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        ui.horizontal_wrapped(|ui| {
            let width = (ui.available_width() - 180.0).clamp(180.0, 480.0);
            text_input(
                ui,
                &mut self.query,
                format!("Search {}…", self.kind.label()),
                width + 26.0,
            );
            ui.checkbox(&mut self.auto, "Auto refresh");
        });
        ui.add_space(8.0);
        caption(
            ui,
            &format!(
                "{} {}",
                self.rows.len(),
                if self.kind == Kind::Images {
                    "image entries"
                } else {
                    "volumes"
                }
            ),
        );
        if let Some(error) = &self.error {
            ui.colored_label(DANGER, error);
        }
        ui.add_space(8.0);
        rule(ui);
        let query = self.query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .filter(|row| terms.iter().all(|word| row.search.contains(word)))
            .collect();
        let by = self.sort.by;
        let sizes = self.kind.fields()[by].0 == "Size";
        // The inventory is in name order, which ties keep.
        rows.sort_by(|a, b| {
            let (a, b) = (&a.cells[by], &b.cells[by]);
            self.sort.apply(if sizes {
                size(a).total_cmp(&size(b))
            } else {
                compare_text(a, b)
            })
        });
        if rows.is_empty() {
            ui.add_space(18.0);
            let message = if !self.loaded {
                format!("Loading {}…", self.kind.label())
            } else if self.error.is_some() {
                "Ensure Docker is running and your account can access the daemon. Refresh to retry."
                    .into()
            } else if self.rows.is_empty() {
                format!("No {} in the current Docker context.", self.kind.label())
            } else {
                format!("No {} match your search.", self.kind.label())
            };
            ui.label(RichText::new(message).color(MUTED));
        }
        let fields = self.kind.fields().iter().enumerate();
        let columns = fields.map(|(index, (key, title))| {
            let width = if index == 0 {
                Column::remainder().at_least(180.0)
            } else {
                Column::initial(150.0).resizable(true)
            };
            let column = Col::new(title, width);
            if matches!(*key, "Size" | "CreatedAt") {
                column.sort_desc(index)
            } else {
                column.sort(index)
            }
        });
        let table = Table::new(("docker_resources", self.kind.label()), columns).min_width(760.0);
        table.show(ui, &mut self.sort, 48.0, rows.len(), |mut row| {
            for (index, cell) in rows[row.index()].cells.iter().enumerate() {
                row.col(|ui| {
                    let color = if index == 0 { TEXT } else { MUTED };
                    let text = RichText::new(cell).color(color);
                    ui.add(egui::Label::new(text).truncate())
                        .on_hover_text(cell);
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_images_and_preserves_multiple_tags_for_one_id() {
        let text = r#"{"Repository":"nginx","Tag":"latest","ID":"sha256:abc","CreatedAt":"2026-01-01","Size":"120MB"}
{"Repository":"nginx","Tag":"stable","ID":"sha256:abc","CreatedAt":"2026-01-01","Size":"120MB"}
{"Repository":"<none>","Tag":"<none>","ID":"sha256:def","CreatedAt":"2026-01-02","Size":"10MB"}"#;
        let rows = parse(Kind::Images, text).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].cells[0], "<none>");
        assert_eq!(rows[1].cells[1], "latest");
        assert!(rows[2].search.contains("nginx stable sha256:abc"));
        assert_eq!(
            &Kind::Images.args()[..4],
            ["image", "ls", "--all", "--no-trunc"]
        );
    }

    #[test]
    fn reads_printed_sizes() {
        assert_eq!(size("120MB"), 120e6);
        assert!(size("1.2GB") > size("980MB") && size("980MB") > size("12.5kB"));
        assert!(size("0B") > size("—"));
    }

    #[test]
    fn parses_volumes_and_rejects_incomplete_or_malformed_inventory() {
        let text = r#"{"Name":"db-data","Driver":"local","Scope":"local","Mountpoint":"/var/lib/docker/volumes/db-data/_data"}"#;
        let rows = parse(Kind::Volumes, text).unwrap();
        assert_eq!(rows[0].cells[0], "db-data");
        assert!(rows[0].search.contains("db-data local"));
        for kind in [Kind::Images, Kind::Volumes] {
            assert!(parse(kind, "not json").is_err());
            assert!(parse(kind, "{}").is_err());
            assert!(parse(kind, "").unwrap().is_empty());
        }
    }
}
