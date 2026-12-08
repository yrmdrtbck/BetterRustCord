//! Offline BetterRustCord change notes, independent of the app updater.

use crate::{app::RustCord, style};
use eframe::egui::{
    self, vec2, Align, Align2, Area, Button, Frame, Id, Label, Layout, Order, RichText, ScrollArea,
    Stroke,
};

pub(super) const TITLE: &str = "BetterRustCord Update History";
pub(super) const TOOL_INDEX: i32 = 2;
const NOTES: &str = include_str!("../../assets/betterrustcord-history.txt");

impl RustCord {
    pub(super) fn update_history_popout(&mut self, ctx: &egui::Context) {
        let Some(opened) = self.update_history_opened else {
            return;
        };
        if self.inbox.is_some() || self.pins.is_some() || self.threads_popout.is_some() {
            self.update_history_opened = None;
            return;
        }
        // Follow the title-bar button if the window is resized or zoomed.
        let Some(button) = ctx.read_response(Id::new(("title_tool", TOOL_INDEX))) else {
            return;
        };
        let anchor = button.rect.right_bottom() + vec2(0.0, 8.0);
        let screen = ctx.screen_rect();
        let t = &self.theme;
        let area = Area::new(Id::new("update_history_popout"))
            .order(Order::Foreground)
            .pivot(Align2::RIGHT_TOP)
            .fixed_pos(anchor)
            .show(ctx, |ui| {
                Frame::popup(ui.style())
                    .fill(t.surface_high)
                    .stroke(Stroke::new(1.0_f32, t.border_subtle))
                    .rounding(8.0)
                    .inner_margin(16.0)
                    .show(ui, |ui| {
                        ui.set_width((screen.width() - 48.0).clamp(0.0, 440.0));
                        let close = ui
                            .horizontal(|ui| {
                                ui.label(style::bold(TITLE).size(20.0).color(t.header_primary));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let glyph = RichText::new(style::icon::CLOSE)
                                        .font(style::icon_font(12.0))
                                        .color(t.interactive_normal);
                                    let close = ui.add(
                                        Button::new(glyph).frame(false).min_size(vec2(24.0, 24.0)),
                                    );
                                    close.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::WidgetType::Button,
                                            true,
                                            "Close update history",
                                        )
                                    });
                                    close
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text("Close")
                                        .clicked()
                                })
                                .inner
                            })
                            .inner;
                        ui.separator();

                        let max_height = (screen.bottom() - anchor.y - 76.0).clamp(0.0, 440.0);
                        let mut scroll = ScrollArea::vertical()
                            .max_height(max_height)
                            .auto_shrink([false, true]);
                        if ctx.cumulative_pass_nr() == opened {
                            scroll = scroll.vertical_scroll_offset(0.0);
                        }
                        scroll.show(ui, |ui| {
                            let lines: Vec<_> = NOTES.lines().map(str::trim).collect();
                            let mut groups: Vec<_> = lines
                                .split(|line| line.is_empty())
                                .filter_map(|group| group.split_first())
                                .collect();
                            // ISO dates sort chronologically without a locale or time zone.
                            groups.sort_unstable_by(|(a, _), (b, _)| b.cmp(a));
                            if groups.is_empty() {
                                ui.label(RichText::new("No update notes yet.").color(t.text_muted));
                            }
                            for (i, (&date, notes)) in groups.into_iter().enumerate() {
                                if i != 0 {
                                    ui.add_space(10.0);
                                }
                                ui.label(style::bold(date).size(15.0).color(t.header_primary));
                                for note in notes.iter().filter_map(|line| line.strip_prefix("- "))
                                {
                                    ui.horizontal_top(|ui| {
                                        ui.label(RichText::new("•").size(14.0).color(t.text_muted));
                                        ui.add(
                                            Label::new(
                                                RichText::new(note).size(14.0).color(t.text_normal),
                                            )
                                            .wrap(),
                                        );
                                    });
                                }
                            }
                        });
                        close
                    })
                    .inner
            });
        // The click that opened the panel is outside it; don't dismiss it.
        if area.inner || (ctx.cumulative_pass_nr() > opened && area.response.clicked_elsewhere()) {
            self.update_history_opened = None;
        }
    }
}
