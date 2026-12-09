use super::*;

struct TitleBar {
    ctx: egui::Context,
    app: RustCord,
    height: f32,
}

impl TitleBar {
    fn new() -> Self {
        let ctx = egui::Context::default();
        let mut app = RustCord::new_for_test(&ctx);
        app.screen = Screen::Main;
        Self {
            ctx,
            app,
            height: 560.0,
        }
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(940.0, self.height) / self.ctx.zoom_factor(),
            )),
            events,
            ..Default::default()
        };
        self.ctx.run(input, |ctx| {
            self.app.handle_shortcuts(ctx);
            self.app.title_bar(ctx);
            self.app.inbox_popout(ctx);
            self.app.update_history_popout(ctx);
            self.app.switcher_ui(ctx);
        })
    }

    fn click(&mut self, pos: egui::Pos2) {
        for pressed in [true, false] {
            self.frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
    }

    fn midpoint(&self, id: egui::Id) -> egui::Pos2 {
        self.ctx
            .read_response(id)
            .expect("missing title bar control")
            .rect
            .center()
    }

    fn history_text(&mut self) -> Vec<String> {
        self.frame(vec![])
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    fn history_button(&self) -> egui::Pos2 {
        self.midpoint(egui::Id::new(("title_tool", 2)))
    }

    fn inbox_button(&self) -> egui::Pos2 {
        self.midpoint(egui::Id::new(("title_tool", 1)))
    }

    fn history_rect(&self) -> Rect {
        self.ctx
            .memory(|m| m.area_rect(egui::Id::new("update_history_popout")))
            .unwrap()
    }
}

#[test]
fn title_bar_starts_without_saved_state_or_a_session() {
    let mut bar = TitleBar::new();
    bar.frame(vec![]);

    assert!(bar.app.config_dir.is_none());
    assert!(bar.app.restore_nav.is_none());
    assert!(bar.app.updater.is_none());
    assert!(matches!(bar.app.conn, crate::app::ConnState::Offline));
    assert!(matches!(
        bar.app.backend.rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    ));
    assert_eq!(bar.app.prefs.zoom, 1.0);
    assert_eq!(bar.ctx.zoom_factor(), 1.0);
}

#[test]
fn history_control_next_to_inbox_toggles_the_popout() {
    let mut bar = TitleBar::new();
    let title = "BetterRustCord Update History";
    assert!(!bar.history_text().iter().any(|text| text == title));

    let history = bar.history_button();
    assert_eq!(history, bar.inbox_button() - vec2(32.0, 0.0));

    bar.click(history);
    assert!(bar.history_text().iter().any(|text| text == title));
    bar.click(history);
    assert!(!bar.history_text().iter().any(|text| text == title));
}

#[test]
fn published_commit_button_is_left_of_history_and_requests_only_its_commit() {
    let mut bar = TitleBar::new();
    let sha = "b".repeat(40);
    let (updater, commands) = crate::updater::Updater::for_test(crate::updater::Status::Available {
        sha: sha.clone(), version: "0.4.43".into(),
    });
    bar.app.updater = Some(updater);
    bar.frame(vec![]);
    bar.ctx.set_zoom_factor(2.0);
    bar.frame(vec![]);
    let output = bar.frame(vec![]);
    let button = bar.midpoint(egui::Id::new("title_update"));
    assert_eq!(button, bar.history_button() - vec2(32.0, 0.0));
    let rect = bar.ctx.read_response(egui::Id::new("title_update")).unwrap().rect;
    assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
        if t.galley.text() == "Friends" && t.pos.x + t.galley.size().x < rect.left())));
    assert!(commands.try_recv().is_err());
    bar.click(button);
    assert_eq!(commands.try_recv().unwrap(), crate::updater::Request::Install(sha));
    assert!(!bar.app.update_confirm);
}

#[test]
fn installed_commit_restart_asks_once_during_voice_and_can_be_reopened() {
    use crate::updater::{Status, Updater};
    let mut bar = TitleBar::new();
    bar.app.voice = Some(crate::voice_call::VoiceSession {
        guild: None, channel: discord::Id(42), gen: 1, joined_at: std::time::Instant::now(), attempt: 0,
        rejoin: None, leave_pending: false, up_since: None, session_id: None, server: None,
        started: true, connected: true, ping: None, speaking: Default::default(), pings: Default::default(),
        stats_open: false, connected_at: None, phase: "Connected", gateway_session: None, bitrate_sent: None,
    });
    let (updater, _commands) = Updater::for_test(Status::RestartPending("0.4.43".into()));
    bar.app.updater = Some(updater);
    bar.app.finish_update(&bar.ctx);
    assert!(bar.app.update_confirm);
    assert!(matches!(bar.app.updater.as_ref().unwrap().status(), Status::Ready(_)));

    // Cancel/close the modal without restarting; the next frame doesn't retry.
    bar.app.update_confirm = false;
    bar.app.finish_update(&bar.ctx);
    assert!(!bar.app.update_confirm);
    bar.frame(vec![]);
    bar.click(bar.midpoint(egui::Id::new("title_update")));
    assert!(bar.app.update_confirm);
    assert!(bar.app.voice.is_some());
}

#[test]
fn friends_title_leaves_history_button_clear_at_max_zoom() {
    let mut bar = TitleBar::new();
    bar.frame(vec![]);
    bar.ctx.set_zoom_factor(2.0);
    bar.frame(vec![]);
    let output = bar.frame(vec![]);
    assert_eq!(bar.ctx.screen_rect().size(), vec2(470.0, 280.0));

    let button = bar
        .ctx
        .read_response(egui::Id::new(("title_tool", update_history::TOOL_INDEX)))
        .unwrap()
        .rect;
    let (title, clip_rect) = output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Friends" => {
                Some((Rect::from_min_size(t.pos, t.galley.size()), s.clip_rect))
            }
            _ => None,
        })
        .expect("Friends title should still be drawn");
    assert!(clip_rect.contains_rect(title), "Friends title is clipped");
    assert!(
        title.right() < button.left(),
        "Friends title {title:?} overlaps history button {button:?}"
    );

    bar.click(button.center());
    assert!(bar.app.update_history_opened.is_some());
}

#[test]
fn history_and_inbox_replace_each_other() {
    let mut bar = TitleBar::new();
    bar.frame(vec![]);
    bar.click(bar.history_button());
    assert!(bar.app.update_history_opened.is_some());
    bar.click(bar.inbox_button());
    assert!(bar.app.inbox.is_some());
    assert!(bar.app.update_history_opened.is_none());
    bar.click(bar.history_button());
    assert!(bar.app.update_history_opened.is_some());
    assert!(bar.app.inbox.is_none());
}

#[test]
fn history_dismisses_on_escape_and_outside_click() {
    let mut bar = TitleBar::new();
    bar.frame(vec![]);
    bar.click(bar.history_button());
    assert!(bar.app.update_history_opened.is_some());
    bar.frame(vec![egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert!(bar.app.update_history_opened.is_none());
    bar.click(bar.history_button());
    assert!(bar.app.update_history_opened.is_some());
    bar.click(pos2(40.0, 200.0));
    assert!(bar.app.update_history_opened.is_none());
}

#[test]
fn switcher_shortcut_takes_precedence_over_same_frame_history_click() {
    let mut bar = TitleBar::new();
    bar.frame(vec![]);
    let pos = bar.history_button();
    let pointer = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    bar.frame(vec![egui::Event::PointerMoved(pos), pointer(true)]);
    bar.frame(vec![pointer(false), switcher_shortcut()]);
    assert!(bar.app.switcher.is_some());
    assert!(bar.app.update_history_opened.is_none());
}

fn switcher_shortcut() -> egui::Event {
    egui::Event::Key {
        key: egui::Key::K,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: if cfg!(target_os = "macos") {
            egui::Modifiers::COMMAND | egui::Modifiers::MAC_CMD
        } else {
            egui::Modifiers::COMMAND | egui::Modifiers::CTRL
        },
    }
}

#[test]
fn quick_switcher_shortcut_replaces_open_history() {
    let mut bar = TitleBar::new();
    bar.frame(vec![]);
    bar.click(bar.history_button());
    bar.frame(vec![]);
    assert!(bar.app.update_history_opened.is_some());
    let history_rect = bar.history_rect();

    bar.frame(vec![switcher_shortcut()]);
    bar.frame(vec![]);
    assert!(bar.app.switcher.is_some());
    let query = bar
        .ctx
        .read_response(egui::Id::new("quick_switcher_query"))
        .unwrap();
    assert!(history_rect.intersects(query.rect));
    let query_on_top = bar.ctx.layer_id_at(query.rect.center()) == Some(query.layer_id);
    let history_closed = bar.app.update_history_opened.is_none();

    bar.frame(vec![egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert_eq!(
        (history_closed, query_on_top, bar.app.switcher.is_none()),
        (true, true, true),
        "shortcut must close history, expose the switcher query, and let one Escape dismiss it",
    );
    assert!(bar.app.update_history_opened.is_none());
}

#[test]
fn history_close_button_dismisses_the_popout() {
    let mut bar = TitleBar::new();
    bar.frame(vec![]);
    bar.click(bar.history_button());
    bar.frame(vec![]);
    bar.click(bar.history_rect().right_top() + vec2(-29.0, 29.0));
    assert!(bar.app.update_history_opened.is_none());
}

#[test]
fn history_starts_with_newest_group_and_scrolls_to_older_notes() {
    let notes = include_str!("../../assets/betterrustcord-history.txt");
    let mut dates: Vec<_> = notes
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with(char::is_numeric))
        .collect();
    dates.sort_unstable();
    let (oldest, newest) = (*dates.first().unwrap(), *dates.last().unwrap());
    let oldest_last_note = notes
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != oldest)
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix("- "))
        .last()
        .unwrap();
    let mut bar = TitleBar::new();
    bar.height = 320.0;
    bar.frame(vec![]);
    bar.click(bar.history_button());
    let first = bar.history_text();
    assert_eq!(
        first
            .iter()
            .find(|t| dates.contains(&t.as_str()))
            .map(String::as_str),
        Some(newest)
    );
    assert!(!first.iter().any(|t| t == oldest));

    bar.frame(vec![
        egui::Event::PointerMoved(bar.history_rect().center()),
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -10_000.0),
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    let scrolled = bar.history_text();
    assert!(scrolled
        .iter()
        .any(|t| t == "BetterRustCord Update History"));
    assert!(scrolled.iter().any(|t| t == oldest_last_note));
    assert!(!scrolled.iter().any(|t| t == newest));

    bar.click(bar.history_button());
    bar.click(bar.history_button());
    assert!(bar.history_text().iter().any(|t| t == newest));
}
