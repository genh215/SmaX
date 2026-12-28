use eframe::egui::{self, color_picker, Color32};

fn try_hex_rgb(text: &str) -> Option<[u8; 3]> {
    let hex = text.strip_prefix('#').unwrap_or(text);
    if hex.len() != 6 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

pub(super) fn parse_hex_rgb(text: &str) -> [u8; 3] {
    try_hex_rgb(text).unwrap_or([31, 90, 166])
}

fn format_hex_rgb(color: Color32) -> String {
    let [r, g, b, _] = color.to_array();
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn clipboard_rgb(text: &str) -> Option<[u8; 3]> {
    let text = text.trim();
    if let Some(rgb) = try_hex_rgb(text) {
        return Some(rgb);
    }
    let text = match text.strip_prefix("rgb(") {
        Some(inner) => inner.strip_suffix(')')?,
        None => text,
    };
    let mut parts = text.split(',').map(str::trim);
    let channels = [parts.next()?, parts.next()?, parts.next()?];
    if parts.next().is_some() {
        return None;
    }
    // egui は通常は sRGB の整数、Linear モードでは小数点以下3桁でコピーする。
    let linear = channels.iter().all(|s| s.contains('.'));
    let mut rgb = [0; 3];
    for (out, channel) in rgb.iter_mut().zip(channels) {
        *out = if linear {
            let value = channel.parse::<f32>().ok()?;
            if !(0.0..=1.0).contains(&value) {
                return None;
            }
            egui::ecolor::gamma_u8_from_linear_f32(value)
        } else {
            channel.parse::<u8>().ok()?
        };
    }
    Some(rgb)
}

#[derive(Clone, Copy)]
enum ColorAction {
    Copy,
    Paste,
}

fn action_button(ui: &mut egui::Ui, action: ColorAction) -> egui::Response {
    let label = match action {
        ColorAction::Copy => "RGBをコピー",
        ColorAction::Paste => "RGBを貼り付け（Ctrl+V）",
    };
    let response = ui.add_sized([26.0, 26.0], egui::Button::new(""));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    let painter = ui.painter();
    let stroke = egui::Stroke::new(1.5_f32, ui.style().interact(&response).fg_stroke.color);
    let point = |x, y| response.rect.center() + egui::vec2(x, y);
    let outline = |x, y, w, h| {
        let rect = egui::Rect::from_min_size(point(x, y), egui::vec2(w, h));
        painter.rect_stroke(rect, 1.5, stroke, egui::StrokeKind::Middle);
    };
    match action {
        ColorAction::Copy => {
            painter.add(egui::Shape::line(
                vec![
                    point(-5.0, 3.0),
                    point(-7.0, 3.0),
                    point(-7.0, -7.0),
                    point(3.0, -7.0),
                    point(3.0, -5.0),
                ],
                stroke,
            ));
            outline(-3.5, -3.5, 10.0, 11.0);
        }
        ColorAction::Paste => {
            painter.add(egui::Shape::line(
                vec![
                    point(-3.0, -5.5),
                    point(-6.0, -5.5),
                    point(-6.0, 7.0),
                    point(6.0, 7.0),
                    point(6.0, -5.5),
                    point(3.0, -5.5),
                ],
                stroke,
            ));
            outline(-3.0, -7.5, 6.0, 4.0);
            for y in [0.0, 3.5] {
                painter.line_segment([point(-3.0, y), point(3.0, y)], stroke);
            }
        }
    }
    response.on_hover_text(label)
}

fn rgb_controls(ui: &mut egui::Ui, color: &mut Color32) {
    use egui::style::NumericColorSpace;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.style_mut().explanation_tooltips = false;
        let mut mode = ui.visuals().numeric_color_space;
        let mode_label = match mode {
            NumericColorSpace::GammaByte => "整数",
            NumericColorSpace::Linear => "小数",
        };
        if ui
            .add_sized([42.0, 24.0], egui::Button::new(mode_label))
            .on_hover_text("RGBの表示を整数（0～255）と小数（0～1）で切り替え")
            .clicked()
        {
            mode = match mode {
                NumericColorSpace::GammaByte => NumericColorSpace::Linear,
                NumericColorSpace::Linear => NumericColorSpace::GammaByte,
            };
            ui.ctx()
                .all_styles_mut(|s| s.visuals.numeric_color_space = mode);
        }
        let mut bytes = color.to_array();
        for (channel, name) in bytes.iter_mut().zip(["R ", "G ", "B "]) {
            let mut linear = egui::ecolor::linear_f32_from_gamma_u8(*channel);
            let input = match mode {
                NumericColorSpace::GammaByte => egui::DragValue::new(channel).speed(0.5),
                NumericColorSpace::Linear => egui::DragValue::new(&mut linear)
                    .range(0.0..=1.0)
                    .speed(0.003)
                    .fixed_decimals(3),
            };
            let response = ui
                .add_sized([62.0, 24.0], input.prefix(name))
                .on_hover_text("ドラッグで調整、クリックで数値を入力");
            if response.changed() && mode == NumericColorSpace::Linear {
                *channel = egui::ecolor::gamma_u8_from_linear_f32(linear);
            }
        }
        let [r, g, b, _] = bytes;
        *color = Color32::from_rgb(r, g, b);
        if action_button(ui, ColorAction::Copy).clicked() {
            let text = match mode {
                NumericColorSpace::GammaByte => format!("{r}, {g}, {b}"),
                NumericColorSpace::Linear => {
                    let [r, g, b] = [r, g, b].map(egui::ecolor::linear_f32_from_gamma_u8);
                    format!("{r:.3}, {g:.3}, {b:.3}")
                }
            };
            ui.ctx().copy_text(text);
        }
        if action_button(ui, ColorAction::Paste).clicked() {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            ui.ctx().request_repaint();
        }
    });
}

fn gradient(ui: &mut egui::Ui, rect: egui::Rect, rows: u32, color: impl Fn(f32, f32) -> Color32) {
    const COLS: u32 = 36;
    let mut mesh = egui::Mesh::default();
    for row in 0..=rows {
        for col in 0..=COLS {
            let x = col as f32 / COLS as f32;
            let y = row as f32 / rows as f32;
            mesh.colored_vertex(rect.lerp_inside(egui::vec2(x, y)), color(x, y));
            if row > 0 && col > 0 {
                let i = row * (COLS + 1) + col;
                mesh.add_triangle(i - COLS - 2, i - COLS - 1, i);
                mesh.add_triangle(i - COLS - 2, i, i - 1);
            }
        }
    }
    ui.painter().add(mesh);
}

fn color_panel(ui: &mut egui::Ui, color: &mut Color32) {
    use egui::ecolor::HsvaGamma;
    const WIDTH: f32 = 300.0;
    ui.set_width(WIDTH);
    rgb_controls(ui, color);

    // 黒や灰色では RGB から色相を復元できないため、操作中の色相と彩度を保持する。
    let id = ui.id().with("hsv");
    let mut hsv = ui
        .data(|d| d.get_temp::<HsvaGamma>(id))
        .filter(|v| Color32::from(*v) == *color)
        .unwrap_or_else(|| HsvaGamma::from(*color));
    ui.horizontal(|ui| {
        ui.monospace(format_hex_rgb(*color));
        color_picker::show_color(ui, *color, egui::vec2(ui.available_width(), 18.0))
            .on_hover_text("選択中の色");
    });

    let (sv, pick) =
        ui.allocate_exact_size(egui::Vec2::splat(WIDTH), egui::Sense::click_and_drag());
    let (strip, hue) =
        ui.allocate_exact_size(egui::vec2(WIDTH, 20.0), egui::Sense::click_and_drag());
    if let Some(pos) = pick.interact_pointer_pos() {
        hsv.s = ((pos.x - sv.left()) / sv.width()).clamp(0.0, 1.0);
        hsv.v = ((sv.bottom() - pos.y) / sv.height()).clamp(0.0, 1.0);
    }
    if let Some(pos) = hue.interact_pointer_pos() {
        hsv.h = ((pos.x - strip.left()) / strip.width()).clamp(0.0, 1.0);
    }
    pick.on_hover_text("横方向は彩度、縦方向は明度");
    hue.on_hover_text("色相");
    ui.data_mut(|d| d.insert_temp(id, hsv));
    *color = hsv.into();

    gradient(ui, sv, 36, |s, y| {
        HsvaGamma {
            s,
            v: 1.0 - y,
            ..hsv
        }
        .into()
    });
    gradient(ui, strip, 1, |h, _| {
        HsvaGamma {
            h,
            s: 1.0,
            v: 1.0,
            a: 1.0,
        }
        .into()
    });
    let center = sv.lerp_inside(egui::vec2(hsv.s, 1.0 - hsv.v));
    let x = egui::lerp(strip.x_range(), hsv.h);
    let cursor = egui::Rect::from_center_size(
        egui::pos2(x, strip.center().y),
        egui::vec2(5.0, strip.height()),
    );
    for stroke in [(3.0, Color32::BLACK), (1.5, Color32::WHITE)] {
        ui.painter().circle_stroke(center, 6.0, stroke);
        ui.painter()
            .rect_stroke(cursor, 1.0, stroke, egui::StrokeKind::Middle);
    }
}

pub(super) fn edit_color(ui: &mut egui::Ui, hex: &mut String, status: &mut String) -> bool {
    let [r, g, b] = parse_hex_rgb(hex);
    let original = Color32::from_rgb(r, g, b);
    let mut color = original;
    let button = ui
        .add(
            egui::Button::new("")
                .min_size(ui.spacing().interact_size)
                .fill(color)
                .stroke((1.0, ui.visuals().widgets.inactive.fg_stroke.color)),
        )
        .on_hover_text(format!(
            "{hex}   クリックで色を編集、Ctrl+V でRGBを貼り付け"
        ));
    let popup = button.id.with("color_picker");
    if button.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup));
    }

    // 他の入力欄にフォーカスがあるときは、ホバーだけで貼り付けを奪わない。
    let focused = ui.memory(|m| m.focused());
    let accepts_paste = ui.memory(|m| {
        m.is_popup_open(popup) || (button.hovered() && !m.any_popup_open() && focused.is_none())
    });
    if accepts_paste {
        ui.input_mut(|input| {
            input.events.retain(|event| {
                let egui::Event::Paste(text) = event else {
                    return true;
                };
                if let Some([r, g, b]) = clipboard_rgb(text) {
                    color = Color32::from_rgb(r, g, b);
                    *status = format!("RGB貼り付け完了（{r}, {g}, {b}）");
                } else if focused.is_some() {
                    return true; // R、G、B の各入力欄への単独の数値はそのまま渡す。
                } else {
                    *status = "色を読み取れない。例 31, 90, 166 または #1f5aa6".into();
                }
                false
            });
        });
        if color != original && focused.is_some() {
            // 数値の編集中に色全体を貼り付けた場合、編集前の値が再適用されるのを防ぐ。
            ui.memory_mut(|m| m.close_popup());
        }
    }

    egui::popup::popup_below_widget(
        ui,
        popup,
        &button,
        egui::popup::PopupCloseBehavior::CloseOnClickOutside,
        |ui| color_panel(ui, &mut color),
    );
    if color == original {
        return false;
    }
    *hex = format_hex_rgb(color);
    ui.ctx().request_repaint();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_and_paste_follow_blue_in_both_modes() {
        use egui::{style::NumericColorSpace, Shape};
        let ctx = egui::Context::default();
        for mode in [NumericColorSpace::GammaByte, NumericColorSpace::Linear] {
            ctx.all_styles_mut(|s| s.visuals.numeric_color_space = mode);
            let mut color = Color32::WHITE;
            let output = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| rgb_controls(ui, &mut color));
            });
            let mut blue = None;
            let mut icons = Vec::new();
            for shape in output.shapes {
                match shape.shape {
                    Shape::Text(t) if t.galley.text().starts_with("B ") => {
                        blue = Some(t.visual_bounding_rect());
                    }
                    Shape::Rect(r) if r.rect.size() == egui::vec2(26.0, 26.0) => icons.push(r.rect),
                    _ => {}
                }
            }
            assert_eq!(icons.len(), 2);
            assert!(blue.unwrap().right() < icons[0].left());
            assert_eq!(icons[0].top(), icons[1].top());
            assert_eq!(icons[1].left() - icons[0].right(), 4.0);
        }
    }

    #[test]
    fn reads_picker_values_and_hex() {
        for text in ["31, 90, 166\r\n", "rgb(31,90,166)", "#1F5aa6", "1f5aa6"] {
            assert_eq!(clipboard_rgb(text), Some([31, 90, 166]));
        }
        assert_eq!(clipboard_rgb("0.000, 0.500, 1.000"), Some([0, 188, 255]));
        assert_eq!(clipboard_rgb("0, 1, 0"), Some([0, 1, 0]));
        for text in [
            "",
            "0,1",
            "0,1,2,3",
            "256,0,0",
            "-1,0,0",
            "1.1,0.0,0.0",
            "#ああ",
        ] {
            assert_eq!(clipboard_rgb(text), None);
        }
    }

    #[test]
    fn pastes_only_into_target_color() {
        use egui::{pos2, Event};
        let ctx = egui::Context::default();
        let mut colors = ["#112233".to_owned(), "#445566".to_owned()];
        let mut frame = |events| {
            let mut centers = [pos2(0.0, 0.0); 2];
            let mut changed = [false; 2];
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        for (i, color) in colors.iter_mut().enumerate() {
                            let row = ui.horizontal(|ui| edit_color(ui, color, &mut String::new()));
                            centers[i] = row.response.rect.center();
                            changed[i] = row.inner;
                        }
                    });
                },
            );
            (centers, changed)
        };
        let ([first, second], _) = frame(vec![]);
        let paste = |s: &str| Event::Paste(s.to_owned());
        assert_eq!(
            frame(vec![Event::PointerMoved(second), paste("10, 20, 30")]).1,
            [false, true]
        );
        let click = |pressed| Event::PointerButton {
            pos: first,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(vec![Event::PointerMoved(first), click(true)]);
        frame(vec![click(false)]);
        frame(vec![Event::PointerMoved(pos2(500.0, 500.0))]);
        assert_eq!(frame(vec![paste("255, 0, 127")]).1, [true, false]);
        assert_eq!(frame(vec![paste("invalid")]).1, [false, false]);
        assert_eq!(colors, ["#ff007f", "#0a141e"]);
    }
}
