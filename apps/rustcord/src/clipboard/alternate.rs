//! Bounded asynchronous alternate X11 image pastes. Only workers touch the
//! alternate clipboard connection or decode its images.

use super::Clip;
use discord::model::Id;
use eframe::egui;
use std::ops::Range;
use std::sync::mpsc::{self, Receiver, TryRecvError};

// Even a hostile or stuck owner cannot create an unlimited number of workers.
const MAX_JOBS: usize = 4;

#[derive(Default)]
pub struct AlternatePaste {
    jobs: Vec<Job>,
    seen: u64,
}

struct Job {
    result: Outcome,
    target: Option<Target>,
}

enum Outcome {
    Receiving(Receiver<Option<Vec<u8>>>),
    Ready(Option<Vec<u8>>),
}

impl Outcome {
    fn poll(&mut self) {
        if let Self::Receiving(receiver) = self {
            *self = Self::Ready(match receiver.try_recv() {
                Ok(image) => image,
                Err(TryRecvError::Disconnected) => None,
                Err(TryRecvError::Empty) => return,
            });
        }
    }
}

struct Target {
    channel: Id,
    fallback: Option<TextFallback>,
}

struct TextFallback {
    text: String,
    draft: String,
    selection: Range<usize>,
}

impl AlternatePaste {
    /// A separate paste has a separate classification: the clipboard may have
    /// changed even when the text representation is identical. A full batch
    /// rejects new work rather than inserting potentially mixed image text.
    pub fn start(
        &mut self,
        ctx: &egui::Context,
        channel: Id,
        draft: &str,
        selection: Range<usize>,
        text: Option<&str>,
    ) -> bool {
        self.start_with(
            ctx,
            channel,
            draft,
            selection,
            text,
            super::x11::read_picture,
        )
    }

    fn start_with(
        &mut self,
        ctx: &egui::Context,
        channel: Id,
        draft: &str,
        selection: Range<usize>,
        text: Option<&str>,
        read: impl FnOnce() -> Option<Vec<u8>> + Send + 'static,
    ) -> bool {
        self.poll();
        if self.jobs.len() >= MAX_JOBS {
            return false;
        }
        let (send, result) = mpsc::sync_channel(1);
        let repaint = ctx.clone();
        if std::thread::Builder::new()
            .name("clipboard-image".into())
            .spawn(move || {
                let _ = send.send(read());
                repaint.request_repaint();
            })
            .is_err()
        {
            return false;
        }
        self.jobs.push(Job {
            result: Outcome::Receiving(result),
            target: Some(Target {
                channel,
                fallback: text.filter(|t| !t.is_empty()).map(|text| TextFallback {
                    text: text.to_owned(),
                    draft: draft.to_owned(),
                    selection,
                }),
            }),
        });
        self.seen = ctx.cumulative_pass_nr();
        true
    }

    pub fn cancel(&mut self) {
        for job in &mut self.jobs {
            // Cancel delivery, not capacity accounting for a running worker.
            job.target = None;
        }
    }

    pub fn finish_pass(&mut self, pass: u64) {
        if self.seen != pass {
            self.cancel();
        }
        self.poll();
    }

    fn poll(&mut self) {
        for job in &mut self.jobs {
            job.result.poll();
        }
        self.jobs
            .retain(|job| job.target.is_some() || matches!(job.result, Outcome::Receiving(_)));
    }

    /// Deliver in action order. Valid text results in this batch share the
    /// current selection; the composer replaces it once with their joined text.
    pub fn settle(
        &mut self,
        pass: u64,
        channel: Id,
        active: bool,
        menu_open: bool,
        draft: &str,
        selection: &Range<usize>,
    ) -> Vec<Clip> {
        self.seen = pass;
        for job in &mut self.jobs {
            if !active
                || job
                    .target
                    .as_ref()
                    .is_some_and(|target| target.channel != channel)
            {
                job.target = None;
            }
            if let Some(target) = &mut job.target {
                if target.fallback.as_ref().is_some_and(|fallback| {
                    fallback.draft != draft || &fallback.selection != selection
                }) {
                    target.fallback = None;
                }
            }
        }
        self.poll();
        // The text menu may still hold ranges into this draft. Wait until it
        // closes before applying a result, but keep tracking the destination.
        if menu_open
            || self
                .jobs
                .iter()
                .any(|job| job.target.is_some() && matches!(job.result, Outcome::Receiving(_)))
        {
            return Vec::new();
        }
        let mut clips = Vec::new();
        self.jobs.retain_mut(|job| {
            let Outcome::Ready(image) = &mut job.result else {
                return true;
            };
            if let Some(target) = job.target.take() {
                if let Some(clip) = image
                    .take()
                    .map(Clip::Image)
                    .or_else(|| target.fallback.map(|fallback| Clip::Text(fallback.text)))
                {
                    clips.push(clip);
                }
            }
            false
        });
        clips
    }

    pub fn is_pending(&self) -> bool {
        !self.jobs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn pending() -> (AlternatePaste, mpsc::SyncSender<Option<Vec<u8>>>) {
        let (send, result) = mpsc::sync_channel(1);
        let paste = AlternatePaste {
            jobs: vec![Job {
                result: Outcome::Receiving(result),
                target: Some(Target {
                    channel: Id(7),
                    fallback: Some(TextFallback {
                        text: "clipboard text".into(),
                        draft: "typed draft".into(),
                        selection: 2..6,
                    }),
                }),
            }],
            seen: 1,
        };
        (paste, send)
    }

    #[test]
    fn image_wins_over_the_captured_text_even_after_typing() {
        let (mut paste, send) = pending();
        send.send(Some(vec![1, 2, 3])).unwrap();
        assert!(
            matches!(paste.settle(2, Id(7), true, false, "edited draft", &(3..3)), v if matches!(v.as_slice(), [Clip::Image(png)] if png == &[1, 2, 3]))
        );
        assert!(!paste.is_pending());
    }

    #[test]
    fn unchanged_selection_gets_the_original_text_once_on_a_miss() {
        let (mut paste, send) = pending();
        assert!(paste
            .settle(2, Id(7), true, false, "typed draft", &(2..6))
            .is_empty());
        send.send(None).unwrap();
        assert!(
            matches!(paste.settle(3, Id(7), true, false, "typed draft", &(2..6)), v if matches!(v.as_slice(), [Clip::Text(text)] if text == "clipboard text"))
        );
        assert!(paste
            .settle(4, Id(7), true, false, "typed draft", &(2..6))
            .is_empty());
    }

    #[test]
    fn changing_draft_or_caret_permanently_disarms_only_the_text() {
        for (draft, range) in [("typing", 2..6), ("typed draft", 3..3)] {
            let (mut paste, send) = pending();
            assert!(paste
                .settle(2, Id(7), true, false, draft, &range)
                .is_empty());
            send.send(None).unwrap();
            // Even typing back to the original draft/caret can't revive it.
            assert!(paste
                .settle(3, Id(7), true, false, "typed draft", &(2..6))
                .is_empty());
            assert!(!paste.is_pending());
        }
    }

    #[test]
    fn leaving_then_revisiting_does_not_revive_a_paste() {
        for new_channel in [None, Some(Id(8)), Some(Id(7))] {
            let (mut paste, send) = pending();
            match new_channel {
                None => paste.finish_pass(2), // no composer rendered
                Some(Id(8)) => {
                    assert!(paste
                        .settle(2, Id(8), true, false, "other draft", &(0..0))
                        .is_empty());
                }
                Some(_) => paste.cancel(), // explicit navigation away and back
            }
            assert!(paste.is_pending());
            send.send(Some(vec![1])).unwrap();
            assert!(paste
                .settle(3, Id(7), true, false, "typed draft", &(2..6))
                .is_empty());
            assert!(!paste.is_pending());
        }
    }

    #[test]
    fn open_composer_menu_holds_the_result_without_cancelling_it() {
        let (mut paste, send) = pending();
        send.send(None).unwrap();
        assert!(paste
            .settle(2, Id(7), true, true, "typed draft", &(2..6))
            .is_empty());
        assert!(
            matches!(paste.settle(3, Id(7), true, false, "typed draft", &(2..6)).as_slice(),
            [Clip::Text(text)] if text == "clipboard text")
        );
    }

    #[test]
    fn distinct_pastes_are_kept_in_order_without_leaking_mixed_text() {
        let (mut paste, first) = pending();
        let (later, result) = mpsc::sync_channel(1);
        paste.jobs.push(Job {
            result: Outcome::Receiving(result),
            target: Some(Target {
                channel: Id(7),
                fallback: Some(TextFallback {
                    text: "image caption".into(),
                    draft: "typed draft".into(),
                    selection: 2..6,
                }),
            }),
        });
        later.send(Some(vec![4, 5, 6])).unwrap();
        assert!(paste
            .settle(2, Id(7), true, false, "typed draft", &(2..6))
            .is_empty());
        first.send(None).unwrap();
        assert!(
            matches!(paste.settle(3, Id(7), true, false, "typed draft", &(2..6)).as_slice(),
            [Clip::Text(text), Clip::Image(image)] if text == "clipboard text" && image == &[4,5,6])
        );
    }

    #[test]
    fn distinct_text_actions_each_keep_their_own_value() {
        let (mut paste, first) = pending();
        let (second, result) = mpsc::sync_channel(1);
        paste.jobs.push(Job {
            result: Outcome::Receiving(result),
            target: Some(Target {
                channel: Id(7),
                fallback: Some(TextFallback {
                    text: " then next".into(),
                    draft: "typed draft".into(),
                    selection: 2..6,
                }),
            }),
        });
        second.send(None).unwrap();
        first.send(None).unwrap();
        assert!(
            matches!(paste.settle(3, Id(7), true, false, "typed draft", &(2..6)).as_slice(),
            [Clip::Text(a), Clip::Text(b)] if a == "clipboard text" && b == " then next")
        );
    }

    #[test]
    fn work_is_off_thread_and_a_cancelled_job_keeps_its_slot_until_done() {
        let ctx = egui::Context::default();
        let (entered, worker_thread) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut paste = AlternatePaste::default();
        assert!(paste.start_with(&ctx, Id(7), "", 0..0, None, move || {
            entered.send(std::thread::current().id()).unwrap();
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
            None
        }));
        assert_ne!(
            worker_thread.recv_timeout(Duration::from_secs(2)).unwrap(),
            std::thread::current().id()
        );
        paste.cancel();
        let mut senders = Vec::new();
        for _ in 1..MAX_JOBS {
            let (send, result) = mpsc::sync_channel(1);
            senders.push(send);
            paste.jobs.push(Job {
                result: Outcome::Receiving(result),
                target: None,
            });
        }
        assert!(
            !paste.start_with(&ctx, Id(8), "", 0..0, Some("other text"), || panic!(
                "queued overflow"
            ))
        );
        release.send(()).unwrap();
        let Outcome::Receiving(result) = &paste.jobs[0].result else {
            panic!("unexpected outcome")
        };
        assert!(result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .is_none());
        assert_eq!(
            result.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        paste.finish_pass(1);
        assert_eq!(paste.jobs.len(), MAX_JOBS - 1);
    }
}
