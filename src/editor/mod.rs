use std::{ops::Range, sync::Arc};

use crate::{
    config::Config,
    document::{Document, byte_at},
};
use eframe::egui::{
    self, Color32, FontFamily, FontId, Id, Key, Pos2, Rect, Stroke, TextEdit,
    text::{CCursor, CCursorRange, LayoutJob},
    text_edit::TextEditState,
};
use typst_syntax::{LinkedNode, Tag, highlight, parse};

#[derive(Default)]
pub struct Editor {
    cache: LayoutJob,
    galley: Option<Arc<egui::Galley>>,
    pub selection: Option<Range<usize>>,
    pub cursor: usize,
    pub anchor: Pos2,
    pub hover: Option<usize>,
    pub line: usize,
    pub column: usize,
    pub chars: usize,
    pub words: usize,
    pub ime: bool,
    pub changed: bool,
}

impl Editor {
    pub fn show(&mut self, ui: &mut egui::Ui, doc: &mut Document, config: &Config) {
        let id = Id::unique(("source", doc.id));
        let font = FontId::new(config.font_size, FontFamily::Monospace);
        let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
        let mut jump = self.selection.take();
        self.changed = false;
        self.hover = None;

        if ui.memory(|m| m.has_focus(id)) {
            for event in ui.input(|i| i.events.clone()) {
                match event {
                    egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                        self.ime = !text.is_empty()
                    }
                    egui::Event::Ime(egui::ImeEvent::Commit(_)) => self.ime = false,
                    _ => {}
                }
            }
            if !self.ime
                && jump.is_none()
                && let Some(range) = state.cursor.char_range()
            {
                let custom_edit = ui.input(|input| {
                    input.events.iter().any(|event| match event {
                        egui::Event::Key {
                            key: Key::Enter | Key::Tab,
                            pressed: true,
                            modifiers,
                            ..
                        } => !modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd,
                        egui::Event::Text(text) => matches!(text.as_str(), "(" | "[" | "{"),
                        _ => false,
                    })
                });
                if custom_edit {
                    let mut undo = state.undoer();
                    undo.add_undo(&(range, doc.text.clone()));
                    jump = edit_input(ui, &mut doc.text, range, config);
                    if jump.is_some() {
                        state.set_undoer(undo);
                    }
                }
                self.changed = jump.is_some();
            }
        } else {
            self.ime = false;
        }

        if let Some(range) = &jump {
            let char_at = |byte| doc.text.get(..byte).map_or(0, |s| s.chars().count());
            state.cursor.set_char_range(Some(CCursorRange::two(
                CCursor::new(char_at(range.start)),
                CCursor::new(char_at(range.end)),
            )));
            state.store(ui.ctx(), id);
            ui.memory_mut(|m| m.request_focus(id));
        }

        let before = doc.text == self.cache.text;
        let wrap_width = if config.wrap {
            (ui.available_width() - 58.).max(48.)
        } else {
            f32::INFINITY
        };
        let visual = ui.visuals().clone();
        egui::ScrollArea::both()
            .id_salt(id)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    let (gutter, _) =
                        ui.allocate_exact_size(egui::vec2(46., 1.), egui::Sense::hover());
                    let mut layouter = |ui: &egui::Ui, buffer: &dyn egui::TextBuffer, _: f32| {
                        let text = buffer.as_str();
                        let normal = visual.text_color();
                        if self.cache.text != text
                            || self.cache.sections.first().is_none_or(|s| {
                                s.format.font_id != font
                                    || s.format.extra_letter_spacing
                                        != if visual.dark_mode { 0. } else { 0.001 }
                            })
                        {
                            self.cache = syntax_job(text, &font, normal, visual.dark_mode);
                            self.galley = None;
                        }
                        if self.cache.wrap.max_width != wrap_width {
                            self.cache.wrap.max_width = wrap_width;
                            self.galley = None;
                        }
                        self.galley
                            .get_or_insert_with(|| {
                                ui.fonts_mut(|fonts| fonts.layout_job(self.cache.clone()))
                            })
                            .clone()
                    };
                    let output = TextEdit::multiline(&mut doc.text)
                        .id(id)
                        .code_editor()
                        .font(font.clone())
                        .margin(egui::Margin::ZERO)
                        .desired_width(wrap_width)
                        .frame(egui::Frame::NONE)
                        .layouter(&mut layouter)
                        .show(ui);
                    self.changed |= output.response.changed();
                    let cursor = output
                        .cursor_range
                        .map_or(CCursor::new(0), |range| range.primary);
                    self.cursor = byte_at(&doc.text, cursor.index.into());
                    let prefix = &doc.text[..self.cursor];
                    self.line = prefix.bytes().filter(|b| *b == b'\n').count() + 1;
                    self.column = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
                    if !before || self.changed {
                        self.chars = doc.text.chars().count();
                        self.words = doc.text.split_whitespace().count();
                    }
                    let caret = output
                        .galley
                        .pos_from_cursor(cursor)
                        .translate(output.galley_pos.to_vec2());
                    self.anchor = caret.left_bottom();
                    if jump.is_some() {
                        ui.scroll_to_rect(caret, Some(egui::Align::Center));
                    }
                    if let Some(pos) = ui.input(|i| i.pointer.hover_pos())
                        && output.text_clip_rect.contains(pos)
                        && output.response.rect.contains(pos)
                    {
                        let cursor = output.galley.cursor_from_pos(pos - output.galley_pos);
                        self.hover = Some(byte_at(&doc.text, cursor.index.into()));
                    }
                    let mut line = 1;
                    let mut first = true;
                    let painter = ui.painter();
                    for row in &output.galley.rows {
                        let y = output.galley_pos.y + row.pos.y;
                        if first && y >= ui.clip_rect().top() - 48. && y < ui.clip_rect().bottom() {
                            let color = if line == self.line {
                                visual.strong_text_color()
                            } else {
                                visual.weak_text_color()
                            };
                            if line == self.line {
                                painter.rect_filled(
                                    Rect::from_min_size(
                                        egui::pos2(gutter.left(), y),
                                        egui::vec2(gutter.width(), row.size.y),
                                    ),
                                    2.,
                                    visual.selection.bg_fill.gamma_multiply(0.38),
                                );
                            }
                            painter.text(
                                egui::pos2(gutter.right() - 5., y + row.size.y / 2.),
                                egui::Align2::RIGHT_CENTER,
                                line,
                                font.clone(),
                                color,
                            );
                        }
                        first = row.ends_with_newline;
                        if first {
                            line += 1;
                        }
                    }
                    if output.response.has_focus() {
                        painter.line_segment(
                            [
                                egui::pos2(output.response.rect.left(), caret.bottom()),
                                egui::pos2(ui.clip_rect().right(), caret.bottom()),
                            ],
                            Stroke::new(1., visual.selection.bg_fill.gamma_multiply(0.42)),
                        );
                    }
                });
            });
    }
}

fn edit_input(
    ui: &egui::Ui,
    text: &mut String,
    selection: CCursorRange,
    config: &Config,
) -> Option<Range<usize>> {
    let selection = selection.as_sorted_char_range();
    let start = byte_at(text, selection.start.into());
    let end = byte_at(text, selection.end.into());
    let line = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let unit = if config.spaces {
        " ".repeat(config.tab_size)
    } else {
        "\t".into()
    };
    let indent = text[line..]
        .chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .collect::<String>();

    let (replacement, caret) = ui.input_mut(|input| {
        if input.consume_key(egui::Modifiers::SHIFT, Key::Tab) {
            let tail = if start == end {
                line
            } else {
                text.as_bytes()[..end.saturating_sub(1)]
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |i| i + 1)
            };
            let stop = text[tail..].find('\n').map_or(text.len(), |i| tail + i);
            let mut removed_first = 0;
            let mut removed_total = 0;
            let replacement = text[line..stop]
                .split('\n')
                .enumerate()
                .map(|(i, row)| {
                    let removed = if row.starts_with('\t') {
                        1
                    } else {
                        row.bytes()
                            .take(config.tab_size)
                            .take_while(|b| *b == b' ')
                            .count()
                    };
                    if i == 0 {
                        removed_first = removed;
                    }
                    removed_total += removed;
                    &row[removed..]
                })
                .collect::<Vec<_>>()
                .join("\n");
            text.replace_range(line..stop, &replacement);
            return Some((
                String::new(),
                Some((
                    start.saturating_sub(removed_first).max(line)
                        ..end.saturating_sub(removed_total).max(line),
                    false,
                )),
            ));
        }
        if input.consume_key(egui::Modifiers::NONE, Key::Tab) {
            if start != end {
                let stop = if text[..end].ends_with('\n') {
                    end - 1
                } else {
                    end
                };
                let replacement = text[line..stop]
                    .split('\n')
                    .map(|row| format!("{unit}{row}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let delta = replacement.len() - (stop - line);
                text.replace_range(line..stop, &replacement);
                return Some((
                    String::new(),
                    Some((start + unit.len()..end + delta, false)),
                ));
            }
            return Some((unit, None));
        }
        if input.consume_key(egui::Modifiers::NONE, Key::Enter) {
            let extra = if text[..start].ends_with(['{', '[', '(']) {
                unit.as_str()
            } else {
                ""
            };
            return Some((format!("\n{indent}{extra}"), None));
        }
        let event_index = input.events.iter().position(|event| {
            matches!(event,
            egui::Event::Text(s) if matches!(s.as_str(), "(" | "[" | "{"))
        })?;
        let egui::Event::Text(open) = input.events.remove(event_index) else {
            return None;
        };
        let close = match open.as_str() {
            "(" => ")",
            "[" => "]",
            _ => "}",
        };
        Some((
            format!("{open}{}{close}", &text[start..end]),
            Some((start + 1..end + 1, true)),
        ))
    })?;
    match caret {
        Some((range, false)) => Some(range),
        Some((range, true)) => {
            text.replace_range(start..end, &replacement);
            Some(range)
        }
        None => {
            text.replace_range(start..end, &replacement);
            let end = start + replacement.len();
            Some(end..end)
        }
    }
}

fn syntax_job(text: &str, font: &FontId, normal: Color32, dark: bool) -> LayoutJob {
    fn visit(
        node: LinkedNode<'_>,
        inherited: Option<Tag>,
        text: &str,
        base: &egui::TextFormat,
        dark: bool,
        job: &mut LayoutJob,
    ) {
        let tag = highlight(&node).or(inherited);
        if node.children().len() != 0 {
            for child in node.children() {
                visit(child, tag, text, base, dark, job);
            }
        } else if let Some(part) = text.get(node.range()) {
            let mut format = base.clone();
            if let Some(tag) = tag {
                let (light, night) = match tag {
                    Tag::Comment => (0x65736a, 0x91a898),
                    Tag::Heading | Tag::Strong | Tag::Emph => (0x1e54a0, 0x9fc6ff),
                    Tag::String | Tag::Raw => (0x236e43, 0xa8d6a0),
                    Tag::Number | Tag::Escape => (0x985017, 0xffbd82),
                    Tag::Function => (0x185b86, 0x91d3f2),
                    Tag::Error => (0xb02036, 0xff8798),
                    Tag::Keyword | Tag::Operator => (0x713398, 0xd7a9ff),
                    Tag::Label | Tag::Ref | Tag::Interpolated => (0x8a3d66, 0xf1a9cd),
                    _ => (0x65629d, 0xb8b4eb),
                };
                let rgb: u32 = if dark { night } else { light };
                format.color = Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
                format.italics = tag == Tag::Emph;
                if tag == Tag::Error {
                    format.underline = Stroke::new(1., format.color);
                }
            }
            job.append(part, 0., format);
        }
    }

    let mut job = LayoutJob::default();
    let format = egui::TextFormat {
        font_id: font.clone(),
        color: normal,
        extra_letter_spacing: if dark { 0. } else { 0.001 },
        ..Default::default()
    };
    visit(
        LinkedNode::new(&parse(text)),
        None,
        text,
        &format,
        dark,
        &mut job,
    );
    job
}

pub fn load_fonts(ctx: &egui::Context, custom: &str) {
    let mut fonts = egui::FontDefinitions::default();
    let korean = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .map(|path| path.join("Fonts").join("malgun.ttf"));
    if let Some(data) = korean.and_then(|path| std::fs::read(path).ok()) {
        fonts
            .font_data
            .insert("korean".into(), egui::FontData::from_owned(data).into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("korean".into());
        }
    }
    if !custom.is_empty()
        && let Ok(data) = std::fs::read(custom)
    {
        fonts
            .font_data
            .insert("editor".into(), egui::FontData::from_owned(data).into());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "editor".into());
    }
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outdent_selection_ending_in_multibyte_character() {
        let ctx = egui::Context::default();
        let modifiers = egui::Modifiers::SHIFT;
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        };
        let mut text = String::from("    한\n    글");
        let range = CCursorRange::two(CCursor::new(4), CCursor::new(11));
        ctx.run_ui(input, |ui| {
            let _ = edit_input(ui, &mut text, range, &Config::default());
        })
        .textures_delta
        .clear();
        assert_eq!(text, "한\n글");
    }
}
