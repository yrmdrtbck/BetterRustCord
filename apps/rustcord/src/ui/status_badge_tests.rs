use super::*;

#[test]
fn status_glyph_cutouts_match_the_composited_row() {
    let base = Color32::from_rgb(18, 18, 20);
    let selected = Color32::from_rgba_premultiplied(24, 24, 26, 41);
    let hover = Color32::from_rgba_premultiplied(18, 18, 19, 31);
    let center = pos2(20.0, 20.0);

    for (overlay, expected) in [
        (Color32::TRANSPARENT, base),
        (selected, Color32::from_rgb(39, 39, 43)),
        (hover, Color32::from_rgb(34, 34, 37)),
    ] {
        let backdrop = composite_status_background(base, overlay);
        assert_eq!(backdrop, expected);
        for (status, border) in [
            ("online", true),
            ("idle", true),
            ("dnd", true),
            ("mobile", true),
            ("offline", true),
            ("invisible", false),
        ] {
            let ctx = egui::Context::default();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    if border {
                        paint_status_dot(ui, center, 5.0, status, backdrop);
                    } else {
                        paint_status_icon(ui, center, 5.0, status, backdrop);
                    }
                });
            });
            let glyph: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Circle(c) if c.center.distance(center) < 5.0 => Some(c.fill),
                    egui::Shape::Rect(r) if r.rect.center().distance(center) < 5.0 => Some(r.fill),
                    _ => None,
                })
                .collect();
            let mut expected = Vec::new();
            if border {
                expected.push(backdrop);
            }
            expected.push(status_color(status));
            if status != "online" {
                expected.push(backdrop);
            }
            assert_eq!(glyph, expected, "{status} with overlay {overlay:?}");
        }
    }
}
