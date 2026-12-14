//! The table behind every tabular page: fixed sortable headers, striped rows
//! that are only drawn while visible, and a scroll bar in its own gutter.
//! Pages choose columns, sort their own rows, and draw the cells.
use crate::ui::{ACCENT, MUTED, TEXT, TEXT_2};
use eframe::egui::{self, RichText, Vec2};
use egui_extras::{Column, TableBuilder, TableRow};
use std::cmp::Ordering;

const HEADER_HEIGHT: f32 = 30.0;
/// Room for the direction mark after a sortable title, kept while it is hidden.
const MARK_WIDTH: f32 = 12.0;

/// The column a table is sorted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sort<K> {
    pub by: K,
    pub descending: bool,
}

impl<K> Sort<K> {
    pub const fn ascending(by: K) -> Self {
        Self {
            by,
            descending: false,
        }
    }

    pub const fn descending(by: K) -> Self {
        Self {
            by,
            descending: true,
        }
    }

    /// Turns the ascending order of two rows into the wanted one.
    pub fn apply(&self, order: Ordering) -> Ordering {
        if self.descending {
            order.reverse()
        } else {
            order
        }
    }
}

/// Compares names without regard to case.
pub fn compare_text(a: &str, b: &str) -> Ordering {
    let a = a.chars().flat_map(char::to_lowercase);
    a.cmp(b.chars().flat_map(char::to_lowercase))
}

pub struct Col<K> {
    title: &'static str,
    width: Column,
    /// The order the first click asks for.
    first: Option<Sort<K>>,
    shown: bool,
}

impl<K> Col<K> {
    pub fn new(title: &'static str, width: Column) -> Self {
        Self {
            title,
            width,
            first: None,
            shown: true,
        }
    }

    /// Makes the header sort by `key`, A to Z first.
    pub fn sort(mut self, key: K) -> Self {
        self.first = Some(Sort::ascending(key));
        self
    }

    /// Makes the header sort by `key`, largest or newest first.
    pub fn sort_desc(mut self, key: K) -> Self {
        self.first = Some(Sort::descending(key));
        self
    }

    /// A hidden column must also be left out when drawing the rows.
    pub fn show_if(mut self, shown: bool) -> Self {
        self.shown = shown;
        self
    }
}

type Lead<'a> = Box<dyn FnOnce(&mut egui::Ui) + 'a>;

pub struct Table<'a, K> {
    id: egui::Id,
    columns: Vec<Col<K>>,
    clickable: bool,
    embedded: bool,
    min_width: f32,
    lead: Option<Lead<'a>>,
}

impl<'a, K: Copy + PartialEq> Table<'a, K> {
    pub fn new(id: impl std::hash::Hash, columns: impl IntoIterator<Item = Col<K>>) -> Self {
        Self {
            id: egui::Id::new(id),
            columns: columns.into_iter().filter(|column| column.shown).collect(),
            clickable: false,
            embedded: false,
            min_width: 0.0,
            lead: None,
        }
    }

    /// Lets whole rows react to clicks through `TableRow::response`.
    pub fn clickable(mut self) -> Self {
        self.clickable = true;
        self
    }

    /// Shows all rows at full height, for pages that scroll as a whole.
    pub fn embedded(mut self) -> Self {
        self.embedded = true;
        self
    }

    /// Scrolls sideways where less than this is available.
    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    /// Draws something before the first title, such as a "select all" box.
    pub fn lead(mut self, lead: impl FnOnce(&mut egui::Ui) + 'a) -> Self {
        self.lead = Some(Box::new(lead));
        self
    }

    /// Clicking a header changes `sort`, which applies to the next frame.
    pub fn show(
        self,
        ui: &mut egui::Ui,
        sort: &mut Sort<K>,
        row_height: f32,
        count: usize,
        row: impl FnMut(TableRow<'_, '_>),
    ) {
        ui.scope(|ui| {
            scroll_beside(ui);
            if ui.available_width() >= self.min_width {
                return self.build(ui, sort, row_height, count, row);
            }
            egui::ScrollArea::horizontal()
                .id_salt(self.id.with("horizontal"))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_min_width(self.min_width);
                    self.build(ui, sort, row_height, count, row);
                });
        });
    }

    fn build(
        self,
        ui: &mut egui::Ui,
        sort: &mut Sort<K>,
        row_height: f32,
        count: usize,
        row: impl FnMut(TableRow<'_, '_>),
    ) {
        let id = ui.id().with(self.id);
        let mut table = TableBuilder::new(ui)
            .id_salt(self.id)
            .striped(true)
            .vscroll(!self.embedded)
            .min_scrolled_height(40.0)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
        if self.clickable {
            table = table.sense(egui::Sense::click());
        }
        for column in &self.columns {
            table = table.column(column.width);
        }
        let mut lead = self.lead;
        table
            .header(HEADER_HEIGHT, |mut header| {
                for column in &self.columns {
                    header.col(|ui| {
                        if let Some(lead) = lead.take() {
                            lead(ui);
                        }
                        heading(ui, id.with(("sort", column.title)), column, sort);
                    });
                }
            })
            .body(|body| body.rows(row_height, count, row));
    }
}

/// Puts scroll bars next to the content instead of on top of it, and keeps
/// them visible. For tables, and for pages that scroll tables along.
pub fn scroll_beside(ui: &mut egui::Ui) {
    let scroll = &mut ui.spacing_mut().scroll;
    scroll.floating_width = 4.0;
    // Row backgrounds reach half the column spacing beyond the last cell.
    scroll.floating_allocated_width = scroll.bar_width + 9.0;
    scroll.dormant_handle_opacity = 0.35;
}

fn heading<K: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: egui::Id,
    column: &Col<K>,
    sort: &mut Sort<K>,
) {
    let title = RichText::new(column.title).size(12.0);
    let Some(first) = column.first else {
        ui.add(egui::Label::new(title.color(MUTED)).truncate());
        return;
    };
    // The whole cell is the target. Only the text is allocated, because
    // resizable columns cannot become narrower than their content.
    let cell = ui.available_rect_before_wrap();
    let response = ui
        .interact(cell, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let active = sort.by == first.by;
    let descending = if active {
        sort.descending
    } else {
        first.descending
    };
    response.widget_info(|| {
        let state = match (active, descending) {
            (false, _) => "",
            (true, false) => ", sorted ascending",
            (true, true) => ", sorted descending",
        };
        let label = format!("Sort by {}{state}", column.title);
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label)
    });
    let pointed = response.hovered() || response.has_focus();
    let color = match (active, pointed) {
        (true, _) => TEXT,
        (false, true) => TEXT_2,
        (false, false) => MUTED,
    };
    let galley = egui::WidgetText::from(title.color(color)).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        (cell.width() - MARK_WIDTH).max(0.0),
        egui::TextStyle::Body,
    );
    let size = galley.size() + Vec2::new(MARK_WIDTH, 0.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().galley(rect.min, galley, color);
    if active || pointed {
        let center = rect.right_center() - Vec2::new(MARK_WIDTH / 2.0 - 1.0, 0.0);
        let tip = if descending { 2.5 } else { -2.5 };
        let points = vec![
            center + Vec2::new(-3.5, -tip),
            center + Vec2::new(3.5, -tip),
            center + Vec2::new(0.0, tip),
        ];
        let color = if active { ACCENT } else { MUTED };
        let mark = egui::Shape::convex_polygon(points, color, egui::Stroke::NONE);
        ui.painter().add(mark);
    }
    if response.clicked() {
        *sort = Sort {
            by: first.by,
            descending: descending ^ active,
        };
        ui.ctx().request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Page {
        sort: Sort<usize>,
        /// Right edge of the row cells, from the last frame.
        cells_right: f32,
    }

    impl Page {
        fn frame(&mut self, ctx: &egui::Context, events: Vec<egui::Event>) -> egui::FullOutput {
            let size = Vec2::new(400.0, 300.0);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let columns = [
                        Col::new("Name", Column::remainder()).sort(0),
                        Col::new("Hidden", Column::exact(50.0)).show_if(false),
                        Col::new("Size", Column::exact(60.0)).sort_desc(1),
                        Col::new("Actions", Column::exact(60.0)),
                    ];
                    Table::new("test", columns).show(ui, &mut self.sort, 20.0, 100, |mut row| {
                        for _ in 0..3 {
                            row.col(|ui| self.cells_right = ui.max_rect().right());
                        }
                    });
                });
            })
        }

        fn click(&mut self, ctx: &egui::Context, title: &str) {
            let output = self.frame(ctx, vec![]);
            let pos = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == title => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                _ => None,
            });
            let pos = pos.expect("header title");
            for pressed in [true, false] {
                let button = egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                self.frame(ctx, vec![egui::Event::PointerMoved(pos), button]);
            }
        }
    }

    fn page() -> (egui::Context, Page) {
        let ctx = egui::Context::default();
        crate::ui::theme(&ctx);
        let mut page = Page {
            sort: Sort::ascending(0),
            cells_right: 0.0,
        };
        for _ in 0..3 {
            page.frame(&ctx, vec![]);
        }
        (ctx, page)
    }

    #[test]
    fn headers_sort_and_reverse_but_plain_titles_do_not() {
        let (ctx, mut page) = page();
        page.click(&ctx, "Name");
        assert_eq!(page.sort, Sort::descending(0));
        page.click(&ctx, "Size");
        assert_eq!(page.sort, Sort::descending(1));
        page.click(&ctx, "Size");
        assert_eq!(page.sort, Sort::ascending(1));
        page.click(&ctx, "Actions");
        assert_eq!(page.sort, Sort::ascending(1));
    }

    #[test]
    fn the_scroll_bar_stays_right_of_the_rows() {
        let (ctx, mut page) = page();
        let output = page.frame(&ctx, vec![]);
        let bar = output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Rect(shape) if shape.rect.width() <= 6.0 && shape.rect.height() > 10.0 => {
                Some(shape.rect)
            }
            _ => None,
        });
        // Row backgrounds extend half the column spacing beyond the cells.
        let rows_right = page.cells_right + ctx.style().spacing.item_spacing.x / 2.0;
        assert!(bar.expect("scroll bar").left() > rows_right);
    }

    #[test]
    fn text_is_compared_without_case() {
        assert_eq!(compare_text("alpha", "Beta"), Ordering::Less);
        assert_eq!(compare_text("ALPHA", "alpha"), Ordering::Equal);
    }
}
