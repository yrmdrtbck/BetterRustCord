//! Keyboard focus for the quick switcher.

use eframe::egui::{self, Event, FontId, Id, Key, TextEdit};

pub(super) fn opened(ctx: &egui::Context) {
    // Read the pass outside data_mut: both access the same context lock.
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        d.insert_temp(opened_id(), pass);
        d.remove::<Vec<Event>>(query_id());
    });
    // Take focus before the composer (or any other text field) sees this pass.
    ctx.memory_mut(|m| m.request_focus(query_id()));
    capture(ctx);
}

fn query_id() -> Id {
    Id::new("quick_switcher_query")
}

pub(super) fn capture(ctx: &egui::Context) {
    // Take these before the background widgets can act on them.
    let mut queued = Vec::new();
    ctx.input_mut(|i| {
        i.events.retain(|e| {
            let defer = matches!(
                e,
                Event::Text(_) | Event::Paste(_) | Event::Ime(_) | Event::Copy | Event::Cut
            ) || matches!(
                e,
                Event::Key { key, .. } if !matches!(key, Key::Escape | Key::Tab)
            );
            if defer {
                queued.push(e.clone());
            }
            !defer
        })
    });
    if !queued.is_empty() {
        ctx.data_mut(|d| {
            d.get_temp_mut_or_default::<Vec<Event>>(query_id())
                .extend(queued)
        });
    }
}

pub(super) fn closed(ctx: &egui::Context) {
    ctx.memory_mut(|m| m.surrender_focus(query_id()));
    ctx.data_mut(|d| d.remove::<Vec<Event>>(query_id()));
}

pub(super) fn draw_query(ui: &mut egui::Ui, query: &mut String) -> bool {
    let id = query_id();
    let mut replayed = 0;
    // egui first lays a new window out invisibly with widgets disabled.
    // Deliver captured input on the first interactive pass.
    if ui.is_sizing_pass() {
        ui.ctx().request_repaint();
    } else {
        let queued = ui
            .data_mut(|d| d.remove_temp::<Vec<Event>>(id))
            .unwrap_or_default();
        replayed = queued.len();
        ui.input_mut(|i| i.events.splice(0..0, queued).for_each(drop));
        ui.memory_mut(|m| m.request_focus(id));
    }
    let submit = !ui.is_sizing_pass() && ui.input(|i| i.key_pressed(Key::Enter));
    ui.add(
        TextEdit::singleline(query)
            .id(id)
            .hint_text("Where would you like to go?")
            .desired_width(f32::INFINITY)
            .font(FontId::proportional(18.0))
            .margin(egui::vec2(10.0, 10.0)),
    )
    .request_focus();
    // TextEdit reads a copy of the events; keep replay local to the query field.
    if replayed != 0 {
        ui.input_mut(|i| i.events.drain(..replayed).for_each(drop));
    }
    submit
}

fn opened_id() -> Id {
    Id::new("switcher_opened")
}

pub(super) fn just_opened(ctx: &egui::Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<u64>(opened_id()))
        .is_some_and(|opened| pass <= opened + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{CentralPanel, Context, RawInput, Window};

    #[test]
    fn opening_routes_same_frame_text_away_from_focused_composer() {
        let ctx = Context::default();
        let composer = Id::new("composer");
        let mut draft = String::from("unsent draft");
        let mut query = String::new();
        let _ = ctx.run(RawInput::default(), |ctx| {
            CentralPanel::default().show(ctx, |ui| {
                ui.add(TextEdit::singleline(&mut draft).id(composer))
                    .request_focus();
            });
        });
        let input = RawInput {
            events: vec![Event::Text("gen".into())],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            assert!(ctx.memory(|m| m.has_focus(composer)));
            opened(ctx);
            CentralPanel::default().show(ctx, |ui| {
                ui.add(TextEdit::singleline(&mut draft).id(composer));
            });
            assert!(ctx.memory(|m| m.has_focus(query_id())));
            Window::new("switcher").show(ctx, |ui| {
                assert!(ctx.memory(|m| m.has_focus(query_id())));
                assert!(!draw_query(ui, &mut query));
            });
        });
        let _ = ctx.run(RawInput::default(), |ctx| {
            CentralPanel::default().show(ctx, |ui| {
                ui.add(TextEdit::singleline(&mut draft).id(composer));
            });
            Window::new("switcher").show(ctx, |ui| {
                assert!(!draw_query(ui, &mut query));
            });
        });
        assert_eq!(query, "gen");
        assert_eq!(draft, "unsent draft");
    }

    #[test]
    fn opening_pass_text_and_enter_are_delivered_together_once() {
        let ctx = Context::default();
        let mut query = String::new();
        let input = RawInput {
            events: vec![
                Event::Text("general".into()),
                Event::Key {
                    key: Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            opened(ctx);
            assert!(just_opened(ctx));
            // The chat header is rendered before the switcher; it must not
            // submit its own search when the switcher takes its focus.
            assert!(!ctx.input(|i| i.key_pressed(Key::Enter)));
            Window::new("switcher").show(ctx, |ui| {
                assert!(!draw_query(ui, &mut query));
            });
        });
        let _ = ctx.run(RawInput::default(), |ctx| {
            Window::new("switcher").show(ctx, |ui| {
                assert!(draw_query(ui, &mut query));
                assert_eq!(query, "general");
                assert!(ui.input(|i| i.events.is_empty()));
            });
            closed(ctx);
            assert!(!ctx.memory(|m| m.has_focus(query_id())));
        });
        let _ = ctx.run(RawInput::default(), |ctx| {
            assert!(!just_opened(ctx));
            Window::new("switcher").show(ctx, |ui| {
                assert!(!draw_query(ui, &mut query));
                assert_eq!(query, "general");
            });
        });
    }
}
