use crate::{
    components::Button,
    keyword_mute::{self, DEFAULT_WORDS, Edits, Hit, Span},
    mute_media::Media,
    text_input::TextInput,
    theme::ActiveTheme,
};
use gpui::{App, Context, Entity, PathPromptOptions, Window, div, prelude::*};
use std::{fs, path::PathBuf};

#[derive(Clone, Copy)]
enum ListenMode {
    Original,
    Candidate,
    Applied,
}

pub(crate) struct MutePanel {
    input: Entity<TextInput>,
    media: Option<Media>,
    hits: Vec<Hit>,
    edits: Edits,
    busy: bool,
    status: String,
}

fn preferences() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("OpenCut").join("keywords.txt"))
}

impl MutePanel {
    pub fn new(cx: &mut App) -> Self {
        let words = preferences()
            .and_then(|p| fs::read_to_string(p).ok())
            .unwrap_or_else(|| DEFAULT_WORDS.into());
        Self {
            input: cx.new(|cx| TextInput::new(words, cx)),
            media: None,
            hits: Vec::new(),
            edits: Edits::default(),
            busy: false,
            status: String::new(),
        }
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        if let Some(media) = &self.media {
            let words = self.input.read(cx).content.to_string();
            self.hits = keyword_mute::search(&words, media.duration);
            self.status = format!("找到 {} 处模拟命中", self.hits.len());
            if let Some(path) = preferences() {
                if let Err(error) =
                    fs::create_dir_all(path.parent().unwrap()).and_then(|_| fs::write(path, words))
                {
                    self.status.push_str(&format!("；词表保存失败：{error}"));
                }
            }
            cx.notify();
        }
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("导入本地视频".into()),
        });
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = picker
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?
                    .and_then(|paths| paths.into_iter().next())
                else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move { Media::open(path) })
                    .await
                    .map(Some)
            }
            .await;
            let _ = this.update(cx, |ui, cx| {
                ui.busy = false;
                match result {
                    Ok(Some(media)) => {
                        ui.media = Some(media);
                        ui.edits = Edits::default();
                        ui.find(cx);
                    }
                    Ok(None) => (),
                    Err(error) => ui.status = error,
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        let Some(media) = self.media.clone() else {
            return;
        };
        let Some(folder) = media.path.parent() else {
            return;
        };
        let name = format!(
            "{}-muted.mov",
            media.path.file_stem().unwrap_or_default().to_string_lossy()
        );
        let picker = cx.prompt_for_new_path(folder, Some(&name));
        let spans = self.edits.applied.clone();
        self.busy = true;
        self.status = "选择 MOV 导出位置".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = picker
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?
                else {
                    return Ok("已取消导出".into());
                };
                if !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("mov"))
                {
                    return Err("请使用 .mov 扩展名".into());
                }
                let _ = this.update(cx, |ui, cx| {
                    ui.status = "正在导出…".into();
                    cx.notify();
                });
                cx.background_executor()
                    .spawn(async move {
                        media.export(&spans, &path)?;
                        Ok(format!("已导出 {}", path.display()))
                    })
                    .await
            }
            .await;
            let _ = this.update(cx, |ui, cx| {
                ui.busy = false;
                ui.status = result.unwrap_or_else(|e| e);
                cx.notify();
            });
        })
        .detach();
    }

    fn listen(&mut self, index: usize, mode: ListenMode, cx: &mut Context<Self>) {
        let Some(media) = self.media.clone() else {
            return;
        };
        let span = self.hits[index].span;
        let spans = match mode {
            ListenMode::Candidate => keyword_mute::merge(
                self.edits
                    .applied
                    .iter()
                    .copied()
                    .chain(std::iter::once(span)),
            ),
            ListenMode::Original => Vec::new(),
            ListenMode::Applied => self.edits.applied.clone(),
        };
        self.busy = true;
        self.status = "正在试听…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { media.listen(span, &spans) })
                .await;
            let _ = this.update(cx, |ui, cx| {
                ui.busy = false;
                ui.status = result.map(|_| "试听结束".into()).unwrap_or_else(|e| e);
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for MutePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = window.theme().colors;
        let unavailable = self.busy || self.media.is_none();
        let duration = self.media.as_ref().map_or(0, |m| m.duration);
        let mut rows = div().flex().flex_col().gap_2();
        for (index, hit) in self.hits.iter().enumerate() {
            let mut buttons = div().flex().flex_wrap().gap_2().child(
                Button::new(
                    ("checked", index),
                    if hit.checked {
                        "☑ 已选"
                    } else {
                        "☐ 选择"
                    },
                )
                .disabled(self.busy)
                .on_click(cx.listener(move |ui, _, _, cx| {
                    ui.hits[index].checked ^= true;
                    cx.notify();
                })),
            );
            for (id, label, start, delta) in [
                ("start-back", "起点 −50ms", true, -50),
                ("start-next", "起点 +50ms", true, 50),
                ("end-back", "终点 −50ms", false, -50),
                ("end-next", "终点 +50ms", false, 50),
            ] {
                let Span {
                    start: left,
                    end: right,
                } = hit.span;
                let next = (if start { left } else { right }).checked_add_signed(delta);
                let valid = next.filter(|v| {
                    if start {
                        *v < right
                    } else {
                        *v > left && *v <= duration
                    }
                });
                buttons = buttons.child(
                    Button::new((id, index), label)
                        .disabled(self.busy || valid.is_none())
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            if let Some(value) = valid {
                                let span = &mut ui.hits[index].span;
                                if start {
                                    span.start = value;
                                } else {
                                    span.end = value;
                                }
                                cx.notify();
                            }
                        })),
                );
            }
            for (id, label, muted) in [
                ("original", "试听原声", ListenMode::Original),
                ("effect", "试听此处静音", ListenMode::Candidate),
                ("applied", "试听已应用结果", ListenMode::Applied),
            ] {
                buttons = buttons.child(
                    Button::new((id, index), label)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |ui, _, _, cx| ui.listen(index, muted, cx))),
                );
            }
            rows = rows.child(
                div()
                    .flex()
                    .flex_col()
                    .p_2()
                    .gap_1()
                    .bg(colors.card)
                    .child(format!(
                        "{}　{:.3} – {:.3} 秒　{}",
                        hit.word,
                        hit.span.start as f64 / 1000.,
                        hit.span.end as f64 / 1000.,
                        if hit.precise {
                            "词级定位"
                        } else {
                            "整句定位 · 待确认"
                        }
                    ))
                    .child(hit.context)
                    .child(buttons),
            );
        }
        div()
            .id("mute-panel")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("import", "导入视频")
                            .disabled(self.busy)
                            .on_click(cx.listener(|ui, _, _, cx| ui.open(cx))),
                    )
                    .child(
                        self.media
                            .as_ref()
                            .map(|m| m.path.display().to_string())
                            .unwrap_or_default(),
                    ),
            )
            .child("关键词（模拟普通话识别）")
            .child(self.input.clone())
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("find", "查找")
                            .disabled(unavailable)
                            .on_click(cx.listener(|ui, _, _, cx| ui.find(cx))),
                    )
                    .child(
                        Button::new("apply", "应用勾选区间")
                            .disabled(unavailable || !self.hits.iter().any(|h| h.checked))
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.edits
                                    .apply(ui.hits.iter().filter(|h| h.checked).map(|h| h.span));
                                ui.status = "已应用勾选区间".into();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("undo", "撤销整批")
                            .disabled(self.busy || !self.edits.can_undo())
                            .on_click(cx.listener(|ui, _, _, cx| {
                                ui.edits.undo();
                                ui.status = "已撤销上一批静音".into();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("export", "导出 MOV")
                            .disabled(unavailable)
                            .on_click(cx.listener(|ui, _, _, cx| ui.export(cx))),
                    ),
            )
            .child(format!(
                "已应用 {} 个静音区间　{}",
                self.edits.applied.len(),
                self.status
            ))
            .child(rows)
    }
}
