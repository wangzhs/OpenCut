use crate::{
    components::{Button, ButtonSize, ButtonVariant},
    keyword_mute::{self, Edits, Hit, Segment, Span},
    mute_media::{Media, PreviewAudio},
    speech,
    text_input::TextInput,
    theme::{ActiveTheme, SemanticColors},
};
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Focusable, HighlightStyle, ListAlignment, ListState,
    MouseButton, PathPromptOptions, Pixels, Point, ScrollHandle, StyledText, Window, canvas, div,
    fill, img, list, point, prelude::*, px, relative, size,
};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct SearchProgress {
    paused: AtomicBool,
    times: Mutex<(u64, u64)>,
    started: Instant,
}

impl Default for SearchProgress {
    fn default() -> Self {
        Self {
            paused: AtomicBool::new(false),
            times: Mutex::new((0, 0)),
            started: Instant::now(),
        }
    }
}

#[derive(Clone, Copy)]
enum Drag {
    Seek,
    Start(usize),
    End(usize),
}

#[derive(Clone, Copy)]
enum PlaybackSource {
    Timeline,
    Review(Span),
}

struct Playback {
    audio: PreviewAudio,
    source: PlaybackSource,
    span: Span,
    started: Instant,
}

struct KeywordDraft {
    fields: Vec<Entity<TextInput>>,
    scroll: ScrollHandle,
    message: Option<String>,
}

struct TranscriptSelection {
    sentence: usize,
    first: usize,
    last: usize,
    origin: Point<Pixels>,
    extended: bool,
    dragging: bool,
}

fn transcript_boundary(layout: &gpui::TextLayout, at: Point<Pixels>, text: &str) -> usize {
    let index = match layout.index_for_position(at) {
        Ok(index) => text.floor_char_boundary(index.min(text.len())),
        Err(index) => return text.floor_char_boundary(index.min(text.len())),
    };
    let Some(ch) = text[index..].chars().next() else {
        return index;
    };
    let end = index + ch.len_utf8();
    if let (Some(left), Some(right)) = (
        layout.position_for_index(index),
        layout.position_for_index(end),
    ) && left.y == right.y
        && (at.x - right.x).abs() < (at.x - left.x).abs()
    {
        end
    } else {
        index
    }
}

impl TranscriptSelection {
    fn range(&self, text: &str) -> Option<Range<usize>> {
        if !self.extended {
            return None;
        }
        let start = text.floor_char_boundary(self.first.min(self.last).min(text.len()));
        let end = text.floor_char_boundary(self.first.max(self.last).min(text.len()));
        (start < end).then_some(start..end)
    }

    fn extend(&mut self, at: usize, position: Point<Pixels>) {
        if self.first != at
            || (self.origin.x - position.x).abs() > px(4.)
            || (self.origin.y - position.y).abs() > px(4.)
        {
            self.extended = true;
        }
        self.last = at;
    }
}

struct SentenceHits {
    sentence: usize,
    hits: Vec<usize>,
}

pub(crate) struct MutePanel {
    keywords: Vec<String>,
    keyword_draft: Option<KeywordDraft>,
    media: Option<Media>,
    media_revision: u64,
    transcript: Option<Vec<Segment>>,
    details_open: bool,
    precise_controls_open: bool,
    quick_adjust: Option<usize>,
    review_ready: bool,
    transcript_list: ListState,
    result_list: ListState,
    result_groups: Vec<SentenceHits>,
    hit_ordinals: Vec<Option<usize>>,
    transcript_hits: Vec<Vec<(Range<usize>, usize)>>,
    transcript_selection: Option<TranscriptSelection>,
    focus: FocusHandle,
    waveform: Arc<Vec<f32>>,
    frame: Option<Arc<gpui::Image>>,
    frame_request: u64,
    hits: Vec<Hit>,
    edits: Edits,
    search: Option<Arc<SearchProgress>>,
    selected: Option<usize>,
    busy: bool,
    status: String,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    zoom: u64,
    view_start: u64,
    anchor: u64,
    cursor: u64,
    drag: Option<Drag>,
    playback: Option<Playback>,
    play_generation: u64,
    muted_playback: bool,
    pause_until: Option<(u64, PlaybackSource)>,
    sentence: Option<usize>,
}

fn clock(ms: u64) -> String {
    format!("{}.{:03}", clock_seconds(ms), ms % 1000)
}

fn clock_seconds(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
    )
}

fn keyword_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|path| path.join("OpenCut"))
}

fn saved_keywords(dir: &Path) -> Vec<String> {
    if let Ok(contents) = fs::read(dir.join("keywords.json")) {
        return serde_json::from_slice(&contents).unwrap_or_default();
    }
    fs::read_to_string(dir.join("keywords.txt"))
        .map(|legacy| keyword_mute::words(&legacy))
        .unwrap_or_default()
}

fn save_keywords(dir: &Path, keywords: &[String]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|err| err.to_string())?;
    serde_json::to_writer(&mut file, keywords).map_err(|err| err.to_string())?;
    file.flush().map_err(|err| err.to_string())?;
    file.persist(dir.join("keywords.json"))
        .map_err(|err| err.error.to_string())?;
    Ok(())
}

impl MutePanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            keywords: keyword_dir()
                .as_deref()
                .map(saved_keywords)
                .unwrap_or_default(),
            keyword_draft: None,
            media: None,
            media_revision: 0,
            transcript: None,
            details_open: false,
            precise_controls_open: false,
            quick_adjust: None,
            review_ready: false,
            transcript_list: ListState::new(0, ListAlignment::Top, px(180.)),
            result_list: ListState::new(0, ListAlignment::Top, px(160.)),
            result_groups: Vec::new(),
            hit_ordinals: Vec::new(),
            transcript_hits: Vec::new(),
            transcript_selection: None,
            focus: cx.focus_handle(),
            waveform: Arc::new(Vec::new()),
            frame: None,
            frame_request: 0,
            hits: Vec::new(),
            edits: Edits::default(),
            search: None,
            selected: None,
            busy: false,
            status: String::new(),
            bounds: Rc::default(),
            zoom: 1,
            view_start: 0,
            anchor: 0,
            cursor: 0,
            drag: None,
            playback: None,
            play_generation: 0,
            muted_playback: false,
            pause_until: None,
            sentence: None,
        }
    }

    pub(crate) fn focus(&self, window: &mut Window) {
        self.focus.focus(window);
    }

    fn duration(&self) -> u64 {
        self.media.as_ref().map_or(0, |media| media.duration)
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        self.stop();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("导入本地音频或视频".into()),
        });
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = picker
                .await
                .map_err(|err| err.to_string())
                .and_then(|result| result.map_err(|err| err.to_string()));
            let _ = this.update(cx, |ui, cx| {
                ui.busy = false;
                match result {
                    Ok(Some(paths)) => {
                        if let Some(path) = paths.into_iter().next() {
                            ui.load(path, cx);
                        }
                    }
                    Ok(None) => (),
                    Err(err) => ui.status = format!("导入失败：{err}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn replace_media(&mut self, media: Option<Media>) {
        if let Some(search) = self.search.take() {
            search.paused.store(true, Ordering::Relaxed);
        }
        self.media = media;
        self.media_revision += 1;
        self.frame_request += 1;
        self.transcript = None;
        self.details_open = false;
        self.precise_controls_open = false;
        self.quick_adjust = None;
        self.review_ready = false;
        self.keyword_draft = None;
        self.transcript_list.reset(0);
        self.result_list.reset(0);
        self.result_groups.clear();
        self.hit_ordinals.clear();
        self.transcript_hits.clear();
        self.transcript_selection = None;
        self.sentence = None;
        self.muted_playback = false;
        self.waveform = Arc::default();
        self.frame = None;
        self.hits.clear();
        self.edits = Edits::default();
        self.selected = None;
        self.zoom = 1;
        self.view_start = 0;
        self.drag = None;
        self.seek(0);
        self.status.clear();
    }

    pub(crate) fn load(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { Media::open(path) })
                .await;
            let mut imported = None;
            let _ = this.update(cx, |ui, cx| {
                ui.busy = false;
                match result {
                    Ok(media) => {
                        ui.replace_media(Some(media.clone()));
                        imported = Some((media, ui.media_revision));
                        ui.load_frame(cx);
                        ui.keyword_draft = Some(ui.new_keyword_draft(cx));
                    }
                    Err(err) => ui.status = format!("导入失败：{err}"),
                }
                cx.notify();
            });
            if let Some((media, revision)) = imported {
                let waveform = cx
                    .background_executor()
                    .spawn(async move { media.waveform() })
                    .await;
                let _ = this.update(cx, |ui, cx| {
                    if ui.media_revision == revision {
                        match waveform {
                            Ok(peaks) => ui.waveform = Arc::new(peaks),
                            Err(err) if ui.status.is_empty() => ui.status = err,
                            Err(_) => (),
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn set_hits(&mut self, words: &[String], cx: &mut Context<Self>) {
        let Some(transcript) = &self.transcript else {
            return;
        };
        self.review_ready = true;
        self.quick_adjust = None;
        self.hits = keyword_mute::find(words, transcript);
        self.result_list.reset(0);
        self.result_groups.clear();
        let mut totals = HashMap::<&str, usize>::new();
        for hit in &self.hits {
            *totals.entry(&hit.word).or_default() += 1;
        }
        let mut counts = HashMap::<&str, usize>::new();
        self.hit_ordinals = self
            .hits
            .iter()
            .map(|hit| {
                let count = counts.entry(&hit.word).or_default();
                *count += 1;
                (totals[hit.word.as_str()] > 1).then_some(*count)
            })
            .collect();
        self.rebuild_transcript_hits();
        self.sentence = None;
        self.selected = None;
        self.apply_checked();
        self.muted_playback = !self.edits.applied.is_empty();
        if let Some(first) = self.result_groups.first().and_then(|group| {
            group
                .hits
                .iter()
                .copied()
                .min_by_key(|&index| self.hit_priority(index))
        }) {
            self.select(first);
            self.load_frame(cx);
        }
        let coarse = self.hits.iter().filter(|hit| !hit.precise).count();
        self.status = match (self.hits.len(), coarse) {
            (0, _) => "没有找到这些关键词".into(),
            (count, 0) => format!("找到 {count} 处，已消音"),
            (count, _) => format!(
                "找到 {count} 处，已消音 {} 处，{coarse} 处需复核",
                count - coarse
            ),
        };
        cx.notify();
    }

    fn rebuild_transcript_hits(&mut self) {
        self.transcript_hits = vec![Vec::new(); self.transcript.as_ref().map_or(0, Vec::len)];
        for (index, hit) in self.hits.iter().enumerate() {
            for occurrence in &hit.occurrences {
                self.transcript_hits[occurrence.segment].push((occurrence.range.clone(), index));
            }
        }
        for marks in &mut self.transcript_hits {
            marks.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
        }
    }

    fn add_text_to_keywords(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.transcript_selection.as_ref() else {
            return;
        };
        let Some(segment) = self
            .transcript
            .as_ref()
            .and_then(|segments| segments.get(selection.sentence))
        else {
            return;
        };
        let Some(range) = selection.range(&segment.text) else {
            return;
        };
        let word = &segment.text[range];
        match self.replace_keywords(
            self.keywords
                .iter()
                .map(String::as_str)
                .chain(std::iter::once(word)),
        ) {
            Ok(keywords) => self.search_keywords(keywords, cx),
            Err(err) => {
                self.status = err;
                cx.notify();
            }
        }
    }

    fn new_keyword_draft(&self, cx: &mut Context<Self>) -> KeywordDraft {
        let mut draft = KeywordDraft {
            fields: self
                .keywords
                .iter()
                .cloned()
                .map(|word| cx.new(|cx| TextInput::new(word, cx)))
                .collect(),
            scroll: ScrollHandle::new(),
            message: None,
        };
        if draft.fields.is_empty() {
            draft
                .fields
                .push(cx.new(|cx| TextInput::new(String::new(), cx)));
        }
        draft
    }

    fn edit_keywords(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop();
        let draft = self.new_keyword_draft(cx);
        draft.fields[0].read(cx).focus_handle(cx).focus(window);
        self.keyword_draft = Some(draft);
        cx.notify();
    }

    fn add_keyword_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.keyword_draft else {
            return;
        };
        let field = cx.new(|cx| TextInput::new(String::new(), cx));
        field.read(cx).focus_handle(cx).focus(window);
        draft.fields.push(field);
        draft.scroll.scroll_to_bottom();
        draft.message = None;
        cx.notify();
    }

    fn confirm_keywords(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.keyword_draft.as_ref() else {
            return;
        };
        let result = self.replace_keywords(
            draft
                .fields
                .iter()
                .map(|field| field.read(cx).content.as_ref()),
        );
        match result {
            Ok(keywords) => {
                self.keyword_draft = None;
                self.focus(window);
                self.search_keywords(keywords, cx);
            }
            Err(err) => {
                if let Some(draft) = &mut self.keyword_draft {
                    draft.message = Some(err);
                }
                cx.notify();
            }
        }
    }

    fn replace_keywords<'a>(
        &self,
        words: impl Iterator<Item = &'a str>,
    ) -> Result<Vec<String>, String> {
        let mut seen = HashSet::new();
        let keywords: Vec<_> = words
            .map(str::trim)
            .filter(|word| !word.is_empty() && seen.insert(word.to_lowercase()))
            .map(str::to_owned)
            .collect();
        if keywords.is_empty() {
            return Err("请输入至少一个关键词".into());
        }
        let dir = keyword_dir().ok_or("无法定位词表保存目录")?;
        save_keywords(&dir, &keywords).map_err(|err| format!("词表保存失败：{err}"))?;
        Ok(keywords)
    }

    fn search_keywords(&mut self, keywords: Vec<String>, cx: &mut Context<Self>) {
        self.keywords = keywords;
        self.transcript_selection = None;
        self.find(cx);
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let words: Vec<_> = self
            .keywords
            .iter()
            .map(|word| word.to_lowercase())
            .collect();
        if self.transcript.is_some() {
            self.set_hits(&words, cx);
        } else {
            self.analyze(Some(words), cx);
        }
    }

    fn analyze(&mut self, words: Option<Vec<String>>, cx: &mut Context<Self>) {
        let Some(media) = self.media.clone() else {
            return;
        };
        if self.search.is_some() || self.transcript.is_some() {
            return;
        }

        let progress = Arc::new(SearchProgress::default());
        self.search = Some(progress.clone());
        self.status = "正在识别普通话…".into();
        cx.notify();

        let state = progress.clone();
        let expected = progress.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    speech::transcribe(&media, &state.paused, |position, newly_recognized| {
                        *state.times.lock().unwrap() = (position, newly_recognized);
                    })
                })
                .await;
            let _ = this.update(cx, |ui, cx| {
                if !ui
                    .search
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &expected))
                {
                    return;
                }
                ui.search = None;
                match result {
                    Ok(Some(segments)) => {
                        ui.transcript_list.reset(segments.len());
                        ui.transcript_hits = vec![Vec::new(); segments.len()];
                        ui.transcript = Some(segments);
                        if let Some(words) = words {
                            ui.set_hits(&words, cx);
                        } else {
                            ui.status = "全文分析完成".into();
                        }
                    }
                    Ok(None) => {
                        ui.status = if words.is_some() {
                            "识别已暂停。回到关键词页面，点击「查找并消音」即可继续。"
                        } else {
                            "识别已暂停。点击「分析全文」即可继续。"
                        }
                        .into()
                    }
                    Err(err) => ui.status = format!("识别失败：{err}"),
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let active = this
                    .update(cx, |ui, cx| {
                        if ui
                            .search
                            .as_ref()
                            .is_some_and(|active| Arc::ptr_eq(active, &progress))
                        {
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !active {
                    break;
                }
            }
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
        let extension = if media.video { "mov" } else { "wav" };
        let name = format!(
            "{}-已消音.{extension}",
            media.path.file_stem().unwrap_or_default().to_string_lossy()
        );
        let picker = cx.prompt_for_new_path(folder, Some(&name));
        let spans = self.edits.applied.clone();
        self.busy = true;
        self.stop();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = picker
                    .await
                    .map_err(|err| err.to_string())?
                    .map_err(|err| err.to_string())?
                else {
                    return Ok("已取消导出".into());
                };
                if !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
                {
                    return Err(format!("请使用 .{extension} 扩展名"));
                }
                let _ = this.update(cx, |ui, cx| {
                    ui.status = "正在导出…".into();
                    cx.notify();
                });
                cx.background_executor()
                    .spawn(async move {
                        media.export(&spans, &path)?;
                        Ok(format!("成品已导出：{}", path.display()))
                    })
                    .await
            }
            .await;
            let _ = this.update(cx, |ui, cx| {
                ui.busy = false;
                ui.status = result.unwrap_or_else(|err| format!("导出失败：{err}"));
                cx.notify();
            });
        })
        .detach();
    }

    fn stop(&mut self) {
        self.play_generation += 1;
        self.playback = None;
        self.pause_until = None;
    }

    fn hit_priority(&self, index: usize) -> u8 {
        let hit = &self.hits[index];
        if !hit.precise && !self.span_is_muted(hit.span) {
            0
        } else if !hit.checked {
            1
        } else {
            2
        }
    }

    fn refresh_result_order(&mut self) {
        let mut by_sentence = std::collections::BTreeMap::<usize, Vec<usize>>::new();
        for (index, hit) in self.hits.iter().enumerate() {
            if let Some(occurrence) = hit.occurrences.first() {
                by_sentence
                    .entry(occurrence.segment)
                    .or_default()
                    .push(index);
            }
        }
        let mut groups: Vec<_> = by_sentence
            .into_iter()
            .map(|(sentence, mut hits)| {
                hits.sort_by_key(|&index| (self.hits[index].span, index));
                SentenceHits { sentence, hits }
            })
            .collect();
        groups.sort_by_key(|group| {
            let priority = group
                .hits
                .iter()
                .map(|&index| self.hit_priority(index))
                .min()
                .unwrap_or(2);
            let start = self
                .transcript
                .as_ref()
                .and_then(|segments| segments.get(group.sentence))
                .map_or(0, |sentence| sentence.span.start);
            (priority, start, group.sentence)
        });
        if groups.len() != self.result_groups.len() {
            self.result_list.reset(groups.len());
        }
        self.result_groups = groups;
    }

    fn apply_checked(&mut self) {
        self.stop();
        self.edits.apply(
            self.hits
                .iter()
                .filter(|hit| hit.checked)
                .map(|hit| hit.span.for_mute()),
        );
        self.refresh_result_order();
        if self.edits.applied.is_empty() {
            self.muted_playback = false;
        }
    }

    fn confirm_estimated_hit(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.hits.get(index).is_some_and(|hit| hit.estimated) {
            return;
        }
        self.apply_one(index);
        self.quick_adjust = None;
        self.status = "已确认这一处消音".into();
        cx.notify();
    }

    fn apply_one(&mut self, index: usize) {
        let hit = &mut self.hits[index];
        hit.checked = true;
        let proposed = self.edits.previewing(hit.span);
        self.stop();
        self.edits.apply(proposed.into_iter());
        self.muted_playback = true;
        self.refresh_result_order();
    }

    fn move_estimated_boundary(
        &mut self,
        index: usize,
        start: bool,
        delta: i64,
        cx: &mut Context<Self>,
    ) {
        let duration = self.duration();
        let Some(hit) = self.hits.get_mut(index).filter(|hit| hit.estimated) else {
            return;
        };
        let span = &mut hit.span;
        if start {
            span.start = span.start.saturating_add_signed(delta).min(span.end - 1);
        } else {
            span.end = span
                .end
                .saturating_add_signed(delta)
                .clamp(span.start + 1, duration);
        }
        let anchor = span.start.saturating_sub(600);
        self.refresh_result_order();
        self.seek(anchor);
        cx.notify();
    }

    fn seek(&mut self, at: u64) {
        self.stop();
        self.anchor = at;
        self.cursor = at;
    }

    fn focus_detail_span(&mut self, span: Span) {
        let duration = self.duration();
        let wanted = (span.end - span.start).saturating_add(5_000).max(7_000);
        self.zoom = (duration / wanted).max(1);
        self.center_view(span.start + (span.end - span.start) / 2);
    }

    fn set_details(&mut self, open: bool, cx: &mut Context<Self>) {
        self.details_open = open;
        self.precise_controls_open = false;
        if open {
            if let Some(index) = self.selected {
                self.focus_detail_span(self.hits[index].span);
            }
            if let Some(sentence) = self.sentence {
                self.transcript_list.scroll_to_reveal_item(sentence);
            }
        } else if let Some(index) = self.selected {
            self.reveal_hit_row(index);
        }
        cx.notify();
    }

    fn reveal_review_details(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.selected != Some(index) {
            self.select(index);
            self.load_frame(cx);
        }
        self.set_details(true, cx);
    }

    fn reveal_hit_row(&self, index: usize) {
        if let Some(row) = self
            .result_groups
            .iter()
            .position(|group| group.hits.contains(&index))
        {
            self.result_list.scroll_to_reveal_item(row);
        }
    }

    fn extend_review_and_listen(&mut self, index: usize, start: bool, cx: &mut Context<Self>) {
        self.move_estimated_boundary(index, start, if start { -100 } else { 100 }, cx);
        self.preview_review(index, cx);
    }

    fn select(&mut self, index: usize) {
        self.select_in_sentence(index, None);
    }

    fn select_in_sentence(&mut self, index: usize, sentence: Option<usize>) {
        if self.quick_adjust != Some(index) {
            self.quick_adjust = None;
        }
        let hit = &self.hits[index];
        let span = hit.span;
        self.sentence =
            sentence.or_else(|| hit.occurrences.first().map(|occurrence| occurrence.segment));
        if let Some(sentence) = self.sentence {
            self.transcript_list.scroll_to_reveal_item(sentence);
        }
        self.selected = Some(index);
        self.reveal_hit_row(index);
        self.precise_controls_open = false;
        let anchor = span.start.saturating_sub(600);
        self.seek(anchor);
        if self.details_open {
            self.focus_detail_span(span);
        } else if anchor < self.view_start || span.end > self.view_start + self.view_length() {
            self.center_view(anchor);
        }
    }

    fn load_frame(&mut self, cx: &mut Context<Self>) {
        self.frame_request += 1;
        let request = self.frame_request;
        let Some(media) = self.media.clone().filter(|media| media.video) else {
            return;
        };
        let at = self
            .selected
            .map_or(self.anchor, |index| self.hits[index].span.start)
            .min(media.duration.saturating_sub(100));
        cx.spawn(async move |this, cx| {
            let bytes = cx
                .background_executor()
                .spawn(async move { media.frame(at) })
                .await;
            let _ = this.update(cx, |ui, cx| {
                if ui.frame_request == request {
                    ui.frame = bytes.ok().map(|bytes| {
                        Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Jpeg, bytes))
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn finish_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag.take() {
            if let Drag::Start(index) | Drag::End(index) = drag {
                self.anchor = self.hits[index].span.start.saturating_sub(600);
                self.cursor = self.anchor;
                self.refresh_result_order();
            }
            self.load_frame(cx);
            cx.notify();
        }
    }

    fn play_transcript(&mut self, sentence: usize, hit: Option<usize>, cx: &mut Context<Self>) {
        if self.busy || self.keyword_draft.is_some() {
            return;
        }
        if let Some(index) = hit {
            self.select_in_sentence(index, Some(sentence));
            self.load_frame(cx);
            self.play(cx);
        } else {
            self.play_sentence(sentence, self.muted_playback, cx);
        }
    }

    fn play_sentence(&mut self, sentence: usize, muted: bool, cx: &mut Context<Self>) {
        let Some(span) = self
            .transcript
            .as_ref()
            .and_then(|text| text.get(sentence))
            .map(|segment| segment.span)
        else {
            return;
        };
        self.selected = None;
        self.quick_adjust = None;
        self.seek(span.start);
        if span.start < self.view_start || span.start >= self.view_start + self.view_length() {
            self.center_view(span.start);
        }
        self.sentence = Some(sentence);
        self.muted_playback = muted;
        self.load_frame(cx);
        self.start_playback(span, PlaybackSource::Timeline, cx);
    }

    fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if let Some(play) = &self.playback {
            let paused = (play.span.end, play.source);
            self.stop();
            self.pause_until = Some(paused);
            cx.notify();
            return;
        }
        let (end, source) = self
            .pause_until
            .take()
            .unwrap_or_else(|| (self.duration(), PlaybackSource::Timeline));
        let start = if self.cursor >= self.duration() {
            0
        } else {
            self.cursor
        };
        self.start_playback(Span { start, end }, source, cx);
    }

    fn set_playback_mode(&mut self, muted: bool, cx: &mut Context<Self>) {
        if self.muted_playback == muted && !self.is_review_playback() {
            return;
        }
        self.muted_playback = muted;
        if let Some((_, source)) = &mut self.pause_until {
            *source = PlaybackSource::Timeline;
        }
        if let Some(end) = self
            .playback
            .as_ref()
            .map(|play| play.span.end)
            .filter(|end| self.cursor < *end)
        {
            self.start_playback(
                Span {
                    start: self.cursor,
                    end,
                },
                PlaybackSource::Timeline,
                cx,
            );
        } else {
            cx.notify();
        }
    }

    fn play(&mut self, cx: &mut Context<Self>) {
        let limit = self
            .selected
            .map(|index| self.hits[index].span.end + 800)
            .or_else(|| {
                self.sentence
                    .and_then(|index| Some(self.transcript.as_ref()?.get(index)?.span.end))
            })
            .unwrap_or(self.anchor + 10_000);
        let end = limit.min(self.anchor + 30_000).min(self.duration());
        self.start_playback(
            Span {
                start: self.anchor,
                end,
            },
            PlaybackSource::Timeline,
            cx,
        );
    }

    fn is_review_playback(&self) -> bool {
        let source = self
            .playback
            .as_ref()
            .map(|play| play.source)
            .or_else(|| self.pause_until.map(|(_, source)| source));
        matches!(source, Some(PlaybackSource::Review(_)))
    }

    fn hit_preview_span(&self, index: usize) -> Span {
        let word = self.hits[index].span;
        Span {
            start: word.start.saturating_sub(600),
            end: word.end.saturating_add(800).min(self.duration()),
        }
    }

    fn preview_review(&mut self, index: usize, cx: &mut Context<Self>) {
        self.start_playback(
            self.hit_preview_span(index),
            PlaybackSource::Review(self.hits[index].span),
            cx,
        );
    }

    fn play_detail_comparison(&mut self, index: usize, muted: bool, cx: &mut Context<Self>) {
        let hit = &self.hits[index];
        let source = if muted && hit.estimated && !self.span_is_muted(hit.span) {
            PlaybackSource::Review(hit.span)
        } else {
            PlaybackSource::Timeline
        };
        self.muted_playback = muted;
        self.start_playback(self.hit_preview_span(index), source, cx);
    }

    fn start_playback(&mut self, span: Span, source: PlaybackSource, cx: &mut Context<Self>) {
        let Some(media) = self.media.clone() else {
            return;
        };
        if span.start >= span.end {
            return;
        }
        let spans = match source {
            PlaybackSource::Timeline if self.muted_playback => self.edits.applied.clone(),
            PlaybackSource::Timeline => Vec::new(),
            PlaybackSource::Review(word) => self.edits.previewing(word),
        };
        // Spawn only after stopping the prior player so two audio streams never overlap.
        self.stop();
        self.cursor = span.start;
        match media.preview(span, &spans) {
            Ok(audio) => {
                self.playback = Some(Playback {
                    audio,
                    source,
                    span,
                    started: Instant::now(),
                })
            }
            Err(err) => {
                self.status = format!("试听失败：{err}");
                cx.notify();
                return;
            }
        }
        let generation = self.play_generation;
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let keep = this
                    .update(cx, |ui, cx| {
                        if generation != ui.play_generation {
                            return false;
                        }
                        let Some(play) = &mut ui.playback else {
                            return false;
                        };
                        match play.audio.child.try_wait() {
                            Ok(None) => {
                                ui.cursor = (play.span.start
                                    + play.started.elapsed().as_millis() as u64)
                                    .min(play.span.end)
                            }
                            Ok(Some(status)) => {
                                let end = play.span.end;
                                ui.playback = None;
                                if status.success() {
                                    ui.cursor = end;
                                } else {
                                    ui.status = "播放器无法播放该片段".into();
                                }
                            }
                            Err(err) => {
                                ui.playback = None;
                                ui.status = format!("播放失败：{err}");
                            }
                        }
                        if ui.cursor >= ui.view_start + ui.view_length()
                            || ui.cursor < ui.view_start
                        {
                            ui.center_view(ui.cursor);
                        }
                        cx.notify();
                        ui.playback.is_some()
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn view_length(&self) -> u64 {
        (self.duration() / self.zoom).max(1)
    }
    fn center_view(&mut self, time: u64) {
        self.view_start = time
            .saturating_sub(self.view_length() / 2)
            .min(self.duration().saturating_sub(self.view_length()));
    }

    fn time_at(&self, x: Pixels) -> u64 {
        let bounds = self.bounds.get();
        let fraction = if bounds.size.width > px(0.) {
            ((x - bounds.left()) / bounds.size.width).clamp(0., 1.)
        } else {
            0.
        };
        (self.view_start + (f64::from(fraction) * self.view_length() as f64).round() as u64)
            .min(self.duration())
    }

    fn drag_to(&mut self, time: u64) {
        match self.drag {
            Some(Drag::Seek) => {
                self.selected = None;
                self.sentence = None;
                self.anchor = time;
                self.cursor = time;
            }
            Some(Drag::Start(index)) => {
                self.hits[index].span.start = time.min(self.hits[index].span.end.saturating_sub(1))
            }
            Some(Drag::End(index)) => {
                self.hits[index].span.end = time.max(self.hits[index].span.start + 1)
            }
            None => (),
        }
    }
}

impl MutePanel {
    fn render_keyword_step(
        &self,
        draft: &KeywordDraft,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = window.theme();
        let colors = theme.colors;
        let mut fields = div()
            .id("keyword-fields")
            .max_h(px(280.))
            .overflow_y_scroll()
            .track_scroll(&draft.scroll)
            .flex()
            .flex_col()
            .gap_2();
        for (index, field) in draft.fields.iter().enumerate() {
            fields = fields.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .rounded_md()
                            .border_1()
                            .border_color(colors.border)
                            .child(field.clone()),
                    )
                    .child(
                        Button::new(("delete-keyword", field.entity_id()), "删除")
                            .variant(ButtonVariant::Outline)
                            .disabled(draft.fields.len() == 1)
                            .on_click(cx.listener(move |ui, _, window, cx| {
                                if let Some(draft) = &mut ui.keyword_draft {
                                    draft.fields.remove(index);
                                    let next = index.min(draft.fields.len() - 1);
                                    draft.fields[next].read(cx).focus_handle(cx).focus(window);
                                    draft.message = None;
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        div()
            .id("keyword-step")
            .flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .p_4()
            .on_key_down(cx.listener(|ui, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && ui.review_ready {
                    ui.keyword_draft = None;
                    ui.focus(window);
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .w_full()
                    .max_w(px(560.))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_6()
                    .border_1()
                    .border_color(colors.border)
                    .rounded(theme.radius)
                    .bg(colors.card)
                    .text_color(colors.card_foreground)
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("2 添加关键词"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child("每框一个词"),
                    )
                    .child(fields)
                    .child(
                        div().flex().child(
                            Button::new("another-keyword", "再加一个")
                                .variant(ButtonVariant::Outline)
                                .on_click(cx.listener(|ui, _, window, cx| {
                                    ui.add_keyword_field(window, cx)
                                })),
                        ),
                    )
                    .when_some(draft.message.clone(), |view, message| {
                        view.child(
                            div()
                                .text_sm()
                                .text_color(colors.destructive)
                                .child(message),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div().flex_1().child(
                                    Button::new("remove-media", "移除素材")
                                        .variant(ButtonVariant::Ghost)
                                        .on_click(cx.listener(|ui, _, window, cx| {
                                            ui.replace_media(None);
                                            ui.focus(window);
                                            cx.notify();
                                        })),
                                ),
                            )
                            .when(self.review_ready, |buttons| {
                                buttons.child(
                                    Button::new("cancel-keywords", "取消")
                                        .variant(ButtonVariant::Outline)
                                        .on_click(cx.listener(|ui, _, window, cx| {
                                            ui.keyword_draft = None;
                                            ui.focus(window);
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                Button::new("confirm-keywords", "查找并消音")
                                    .size(ButtonSize::Large)
                                    .on_click(cx.listener(|ui, _, window, cx| {
                                        ui.confirm_keywords(window, cx)
                                    })),
                            ),
                    ),
            )
    }
}

impl MutePanel {
    fn estimated_hit_controls(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let applied = self.span_is_muted(self.hits[index].span);
        let mut controls = div().flex().flex_wrap().items_center().gap_2();
        if self.precise_controls_open {
            for (id, label, start, delta) in [
                ("review-start-earlier", "起点早 0.1 秒", true, -100),
                ("review-start-later", "起点晚 0.1 秒", true, 100),
                ("review-end-earlier", "终点早 0.1 秒", false, -100),
                ("review-end-later", "终点晚 0.1 秒", false, 100),
            ] {
                controls = controls.child(
                    Button::new(id, label)
                        .variant(ButtonVariant::Outline)
                        .disabled(self.busy || applied)
                        .on_click(cx.listener(move |ui, _, _, cx| {
                            ui.move_estimated_boundary(index, start, delta, cx)
                        })),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("detail-more-before", "开头还有声音")
                            .variant(ButtonVariant::Secondary)
                            .disabled(
                                self.busy || applied || self.hits[index].span.for_mute().start == 0,
                            )
                            .on_click(cx.listener(move |ui, _, _, cx| {
                                ui.extend_review_and_listen(index, true, cx)
                            })),
                    )
                    .child(
                        Button::new("detail-more-after", "结尾还有声音")
                            .variant(ButtonVariant::Secondary)
                            .disabled(
                                self.busy
                                    || applied
                                    || self.hits[index].span.end >= self.duration(),
                            )
                            .on_click(cx.listener(move |ui, _, _, cx| {
                                ui.extend_review_and_listen(index, false, cx)
                            })),
                    )
                    .child(
                        Button::new(
                            "show-precise-controls",
                            if self.precise_controls_open {
                                "收起精确微调"
                            } else {
                                "精确微调"
                            },
                        )
                        .variant(ButtonVariant::Ghost)
                        .on_click(cx.listener(|ui, _, _, cx| {
                            ui.precise_controls_open = !ui.precise_controls_open;
                            cx.notify();
                        })),
                    )
                    .child(
                        Button::new(
                            "review-confirm",
                            if applied { "已消音" } else { "确认消音" },
                        )
                        .disabled(self.busy || applied)
                        .on_click(
                            cx.listener(move |ui, _, _, cx| ui.confirm_estimated_hit(index, cx)),
                        ),
                    ),
            )
            .child(controls)
    }

    fn render_transcript(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = window.theme().colors;
        let panel = cx.entity().downgrade();
        let has_text = self
            .transcript
            .as_ref()
            .is_some_and(|text| !text.is_empty());
        div()
            .w((window.viewport_size().width * 0.30).clamp(px(283.), px(410.)))
            .flex_none()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(colors.sidebar)
            .border_r_1()
            .border_color(colors.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_3()
                    .border_b_1()
                    .border_color(colors.border)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("全文转录")
                    .when(has_text, |header| {
                        header.child(
                            Button::new("keyword-from-text", "加入关键词并消音")
                                .disabled(
                                    self.busy
                                        || !self.transcript_selection.as_ref().is_some_and(
                                            |selection| selection.extended && !selection.dragging,
                                        ),
                                )
                                .on_click(cx.listener(|ui, _, _, cx| ui.add_text_to_keywords(cx))),
                        )
                    })
                    .when(self.transcript.is_none(), |header| {
                        header.child(
                            Button::new("analyze-transcript", "分析全文")
                                .disabled(
                                    self.busy
                                        || self.search.is_some()
                                        || self.keyword_draft.is_some(),
                                )
                                .on_click(cx.listener(|ui, _, _, cx| ui.analyze(None, cx))),
                        )
                    }),
            )
            .when(
                !has_text && (self.search.is_some() || self.transcript.is_some()),
                |view| {
                    view.child(
                        div()
                            .p_3()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child(if self.search.is_some() {
                                "正在转录…"
                            } else {
                                "没有识别到语音"
                            }),
                    )
                },
            )
            .when(has_text, |view| {
                view.child(
                    list(self.transcript_list.clone(), move |index, _, cx| {
                        let Some(entity) = panel.upgrade() else {
                            return div().into_any_element();
                        };
                        let ui = entity.read(cx);
                        let Some(segment) = ui.transcript.as_ref().and_then(|text| text.get(index))
                        else {
                            return div().into_any_element();
                        };
                        let text = segment.text.clone();
                        let selection = ui
                            .transcript_selection
                            .as_ref()
                            .filter(|entry| entry.sentence == index)
                            .and_then(|entry| entry.range(&text));
                        let marks = ui.transcript_hits[index].clone();
                        let mut boundaries = vec![0, text.len()];
                        for (range, _) in &marks {
                            boundaries.extend([range.start, range.end]);
                        }
                        if let Some(range) = &selection {
                            boundaries.extend([range.start, range.end]);
                        }
                        boundaries.sort_unstable();
                        boundaries.dedup();
                        let highlights = boundaries
                            .windows(2)
                            .filter_map(|cut| {
                                let range = cut[0]..cut[1];
                                if selection
                                    .as_ref()
                                    .is_some_and(|selected| selected.contains(&range.start))
                                {
                                    return Some((
                                        range,
                                        HighlightStyle {
                                            color: Some(colors.primary_foreground),
                                            background_color: Some(colors.primary),
                                            ..Default::default()
                                        },
                                    ));
                                }
                                let (_, hit) =
                                    marks.iter().find(|(mark, _)| mark.contains(&range.start))?;
                                let active =
                                    ui.selected == Some(*hit) && ui.sentence == Some(index);
                                let mark = &ui.hits[*hit];
                                let color = if ui.span_is_muted(mark.span) {
                                    colors.chart_2
                                } else if !mark.precise {
                                    colors.chart_4
                                } else {
                                    colors.chart_3
                                };
                                Some((
                                    range,
                                    HighlightStyle {
                                        color: Some(if active {
                                            colors.primary_foreground
                                        } else {
                                            color
                                        }),
                                        background_color: Some(if active {
                                            colors.primary
                                        } else {
                                            color.opacity(0.15)
                                        }),
                                        font_weight: Some(gpui::FontWeight::SEMIBOLD),
                                        ..Default::default()
                                    },
                                ))
                            })
                            .collect::<Vec<_>>();
                        let text: gpui::SharedString = text.into();
                        let styled = StyledText::new(text.clone()).with_highlights(highlights);
                        let down_text = text.clone();
                        let move_text = text.clone();
                        let down_layout = styled.layout().clone();
                        let move_layout = down_layout.clone();
                        let up_layout = down_layout.clone();
                        let down_panel = panel.clone();
                        let move_panel = panel.clone();
                        let up_panel = panel.clone();
                        let out_panel = panel.clone();
                        let start = segment.span.start;
                        let active = ui.sentence == Some(index);
                        let time_panel = panel.clone();
                        div()
                            .id(("transcript-line", index))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .px_3()
                            .py_2()
                            .border_b_1()
                            .border_color(colors.border)
                            .bg(if active {
                                colors.accent
                            } else {
                                colors.sidebar
                            })
                            .cursor_pointer()
                            .child(
                                div()
                                    .id(("transcript-time", index))
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(clock(start))
                                    .on_click(move |_, _, cx| {
                                        let _ = time_panel.update(cx, |ui, cx| {
                                            ui.play_transcript(index, None, cx)
                                        });
                                    }),
                            )
                            .child(
                                div()
                                    .id(("transcript-text", index))
                                    .text_sm()
                                    .line_height(px(22.))
                                    .cursor_text()
                                    .child(styled)
                                    .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                                        let at = transcript_boundary(
                                            &down_layout,
                                            event.position,
                                            &down_text,
                                        );
                                        let _ = down_panel.update(cx, |ui, cx| {
                                            if ui.busy || ui.keyword_draft.is_some() {
                                                return;
                                            }
                                            ui.transcript_selection = Some(TranscriptSelection {
                                                sentence: index,
                                                first: at,
                                                last: at,
                                                origin: event.position,
                                                extended: false,
                                                dragging: true,
                                            });
                                            cx.notify();
                                        });
                                    })
                                    .on_mouse_move(move |event, _, cx| {
                                        let _ = move_panel.update(cx, |ui, cx| {
                                            if let Some(selection) = &mut ui.transcript_selection
                                                && selection.sentence == index
                                                && selection.dragging
                                            {
                                                let at = transcript_boundary(
                                                    &move_layout,
                                                    event.position,
                                                    &move_text,
                                                );
                                                selection.extend(at, event.position);
                                                cx.notify();
                                            }
                                        });
                                    })
                                    .on_mouse_up(MouseButton::Left, move |event, _, cx| {
                                        let _ = up_panel.update(cx, |ui, cx| {
                                            let Some(selection) = &mut ui.transcript_selection
                                            else {
                                                return;
                                            };
                                            if selection.sentence != index || !selection.dragging {
                                                return;
                                            }
                                            let at = transcript_boundary(
                                                &up_layout,
                                                event.position,
                                                &text,
                                            );
                                            selection.extend(at, event.position);
                                            selection.dragging = false;
                                            if !selection.extended {
                                                ui.transcript_selection = None;
                                                let at = up_layout
                                                    .index_for_position(event.position)
                                                    .unwrap_or_else(|byte| byte);
                                                let hit = marks
                                                    .iter()
                                                    .find(|(range, _)| range.contains(&at))
                                                    .map(|(_, hit)| *hit);
                                                ui.play_transcript(index, hit, cx);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                                        let _ = out_panel.update(cx, |ui, cx| {
                                            if let Some(selection) = &mut ui.transcript_selection
                                                && selection.sentence == index
                                                && selection.dragging
                                            {
                                                selection.dragging = false;
                                                cx.notify();
                                            }
                                        });
                                    }),
                            )
                            .into_any_element()
                    })
                    .flex_1()
                    .min_h_0(),
                )
            })
    }
}

impl MutePanel {
    fn span_is_muted(&self, span: Span) -> bool {
        let span = span.for_mute();
        let index = self
            .edits
            .applied
            .partition_point(|current| current.end <= span.start);
        self.edits
            .applied
            .get(index)
            .is_some_and(|current| current.start <= span.start && span.end <= current.end)
    }

    fn render_hits(&self, cx: &Context<Self>) -> impl IntoElement {
        let panel = cx.entity().downgrade();
        list(self.result_list.clone(), move |row, window, cx| {
            let Some(entity) = panel.upgrade() else {
                return div().into_any_element();
            };
            let ui = entity.read(cx);
            let Some(group) = ui.result_groups.get(row) else {
                return div().into_any_element();
            };
            let Some(sentence) = ui
                .transcript
                .as_ref()
                .and_then(|segments| segments.get(group.sentence))
            else {
                return div().into_any_element();
            };
            let colors = window.theme().colors;
            let sentence_index = group.sentence;
            let original_panel = panel.clone();
            let muted_panel = panel.clone();
            let selected = ui.selected.filter(|index| group.hits.contains(index));
            let highlight = selected
                .and_then(|index| ui.hits[index].occurrences.first())
                .map(|occurrence| occurrence.range.clone())
                .filter(|range| sentence.text.get(range.clone()).is_some())
                .map(|range| {
                    (
                        range,
                        HighlightStyle {
                            color: Some(colors.primary_foreground),
                            background_color: Some(colors.primary),
                            font_weight: Some(gpui::FontWeight::SEMIBOLD),
                            ..Default::default()
                        },
                    )
                });
            div()
                .px_3()
                .py_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .rounded_md()
                        .border_1()
                        .border_color(if selected.is_some() {
                            colors.accent
                        } else {
                            colors.border
                        })
                        .bg(colors.card)
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap_3()
                                .px_3()
                                .py_2()
                                .min_w_0()
                                .text_sm()
                                .line_height(px(22.))
                                .border_b_1()
                                .border_color(colors.border)
                                .child(
                                    div().flex_1().min_w_0().child(
                                        StyledText::new(sentence.text.clone())
                                            .with_highlights(highlight),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            Button::new(
                                                ("sentence-original", sentence_index),
                                                "听整句原声",
                                            )
                                            .variant(ButtonVariant::Outline)
                                            .disabled(ui.busy)
                                            .on_click(
                                                move |_, _, cx| {
                                                    let _ = original_panel.update(cx, |ui, cx| {
                                                        ui.play_sentence(sentence_index, false, cx)
                                                    });
                                                },
                                            ),
                                        )
                                        .child(
                                            Button::new(
                                                ("sentence-muted", sentence_index),
                                                "听整句消音",
                                            )
                                            .variant(ButtonVariant::Secondary)
                                            .disabled(ui.busy)
                                            .on_click(
                                                move |_, _, cx| {
                                                    let _ = muted_panel.update(cx, |ui, cx| {
                                                        ui.play_sentence(sentence_index, true, cx)
                                                    });
                                                },
                                            ),
                                        ),
                                ),
                        )
                        .children(
                            group
                                .hits
                                .iter()
                                .map(|&index| ui.render_hit_row(index, colors, &panel)),
                        ),
                )
                .into_any_element()
        })
        .flex_1()
        .min_h_0()
    }

    fn render_hit_row(
        &self,
        index: usize,
        colors: SemanticColors,
        panel: &gpui::WeakEntity<Self>,
    ) -> impl IntoElement {
        let ui = self;
        let hit = &ui.hits[index];
        let applied = ui.span_is_muted(hit.span);
        let row_panel = panel.clone();
        let check_panel = panel.clone();
        let listen_panel = panel.clone();
        let confirm_panel = panel.clone();
        let detail_panel = panel.clone();
        let early_panel = panel.clone();
        let late_panel = panel.clone();
        let precision_panel = panel.clone();
        let quick_open = ui.quick_adjust == Some(index);
        let estimated = hit.estimated;
        div()
            .flex()
            .flex_col()
            .px_2()
            .py_1()
            .child(
                div()
                    .id(("result", index))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if ui.selected == Some(index) {
                        colors.accent
                    } else {
                        colors.card
                    })
                    .when(!ui.busy, |row| {
                        row.cursor_pointer()
                            .hover(move |style| style.bg(colors.accent))
                            .on_click(move |_, _, cx| {
                                let _ = row_panel.update(cx, |ui, cx| {
                                    ui.select(index);
                                    ui.load_frame(cx);
                                    ui.play(cx);
                                });
                            })
                    })
                    .child(
                        Button::new(("check", index), if hit.checked { "✓" } else { "" })
                            .size(ButtonSize::IconSmall)
                            .variant(if hit.checked {
                                ButtonVariant::Default
                            } else {
                                ButtonVariant::Outline
                            })
                            .disabled(ui.busy)
                            .on_click(move |_, _, cx| {
                                let _ = check_panel.update(cx, |ui, cx| {
                                    ui.hits[index].checked ^= true;
                                    ui.refresh_result_order();
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .text_sm()
                            .child(div().max_w(px(134.)).truncate().child(hit.word.clone()))
                            .when_some(ui.hit_ordinals[index], |label, ordinal| {
                                label.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(format!("第 {ordinal} 处")),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(clock(hit.span.start)),
                            ),
                    )
                    .child(div().flex_1())
                    .when(applied || !hit.precise, |row| {
                        row.child(
                            div()
                                .text_xs()
                                .flex_none()
                                .rounded_sm()
                                .px_2()
                                .py_1()
                                .text_color(if applied {
                                    colors.chart_2
                                } else {
                                    colors.chart_4
                                })
                                .bg(if applied {
                                    colors.chart_2.opacity(0.10)
                                } else {
                                    colors.chart_4.opacity(0.12)
                                })
                                .child(if applied { "已消音" } else { "需复核" }),
                        )
                    })
                    .when(!ui.details_open && !applied && !hit.precise, |row| {
                        row.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_1()
                                .when(hit.estimated, |actions| {
                                    actions
                                        .child(
                                            Button::new(("listen-review", index), "听消音效果")
                                                .variant(ButtonVariant::Secondary)
                                                .disabled(ui.busy)
                                                .on_click(move |_, _, cx| {
                                                    let _ = listen_panel.update(cx, |ui, cx| {
                                                        ui.select(index);
                                                        ui.load_frame(cx);
                                                        ui.preview_review(index, cx);
                                                    });
                                                }),
                                        )
                                        .child(
                                            Button::new(("confirm-review", index), "确认消音")
                                                .disabled(ui.busy)
                                                .on_click(move |_, _, cx| {
                                                    let _ = confirm_panel.update(cx, |ui, cx| {
                                                        ui.confirm_estimated_hit(index, cx)
                                                    });
                                                }),
                                        )
                                })
                                .child(
                                    Button::new(
                                        ("adjust-review", index),
                                        if quick_open { "收起微调" } else { "微调" },
                                    )
                                    .variant(ButtonVariant::Outline)
                                    .disabled(ui.busy)
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = detail_panel.update(cx, |ui, cx| {
                                                if !estimated {
                                                    ui.reveal_review_details(index, cx);
                                                } else if quick_open {
                                                    ui.quick_adjust = None;
                                                    cx.notify();
                                                } else {
                                                    ui.select(index);
                                                    ui.quick_adjust = Some(index);
                                                    cx.notify();
                                                }
                                            });
                                        },
                                    ),
                                ),
                        )
                    }),
            )
            .when(
                quick_open && !ui.details_open && hit.estimated && !applied,
                |item| {
                    item.child(
                        div().flex().justify_end().pr_2().pb_1().child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(colors.muted)
                                .child(
                                    Button::new(("review-more-before", index), "开头还有声音")
                                        .variant(ButtonVariant::Secondary)
                                        .disabled(ui.busy || hit.span.for_mute().start == 0)
                                        .on_click(move |_, _, cx| {
                                            let _ = early_panel.update(cx, |ui, cx| {
                                                ui.extend_review_and_listen(index, true, cx)
                                            });
                                        }),
                                )
                                .child(
                                    Button::new(("review-more-after", index), "结尾还有声音")
                                        .variant(ButtonVariant::Secondary)
                                        .disabled(ui.busy || hit.span.end >= ui.duration())
                                        .on_click(move |_, _, cx| {
                                            let _ = late_panel.update(cx, |ui, cx| {
                                                ui.extend_review_and_listen(index, false, cx)
                                            });
                                        }),
                                )
                                .child(
                                    Button::new(("review-precise", index), "详细调整")
                                        .variant(ButtonVariant::Ghost)
                                        .on_click(move |_, _, cx| {
                                            let _ = precision_panel.update(cx, |ui, cx| {
                                                ui.reveal_review_details(index, cx)
                                            });
                                        }),
                                ),
                        ),
                    )
                },
            )
    }
}

impl MutePanel {
    fn render_import_step(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = window.theme().colors;
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_4()
                    .w_full()
                    .max_w(px(520.))
                    .p_6()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.card)
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("1 导入素材"),
                    )
                    .child(
                        Button::new(
                            "import",
                            if self.busy {
                                "正在打开…"
                            } else {
                                "选择视频或音频"
                            },
                        )
                        .size(ButtonSize::Large)
                        .disabled(self.busy)
                        .on_click(cx.listener(|ui, _, _, cx| ui.open(cx))),
                    )
                    .when(!self.status.is_empty(), |view| {
                        view.child(
                            div()
                                .text_sm()
                                .text_color(colors.destructive)
                                .child(self.status.clone()),
                        )
                    }),
            )
    }

    fn render_search_progress(&self, window: &Window) -> impl IntoElement {
        let colors = window.theme().colors;
        let view = div().w_full().text_sm().text_color(colors.muted_foreground);
        let Some(search) = self.search.as_ref() else {
            return view.child(self.status.clone());
        };
        let total = self.duration().max(1);
        let (position, newly_recognized) = *search.times.lock().unwrap();
        let position = position.min(total);
        let fraction = position as f32 / total as f32;
        let tenths_percent = u128::from(position) * 1000 / u128::from(total);
        let elapsed = search.started.elapsed();
        let detail = if search.paused.load(Ordering::Relaxed) {
            Some("当前一段处理完后暂停，已完成的结果会保存".to_owned())
        } else if newly_recognized >= 180_000
            && elapsed >= Duration::from_secs(15)
            && position < total
        {
            let estimate = (elapsed.as_secs_f64() * (total - position) as f64
                / newly_recognized as f64) as u64;
            Some(format!(
                "预计还需 {}",
                clock_seconds(estimate.saturating_mul(1000))
            ))
        } else {
            None
        };

        view.flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap_2()
                    .child(format!(
                        "已分析 {} / {}",
                        clock_seconds(position),
                        clock_seconds(total)
                    ))
                    .child(format!("{}.{}%", tenths_percent / 10, tenths_percent % 10)),
            )
            .child(
                div()
                    .w_full()
                    .h(px(8.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(colors.muted)
                    .child(div().h_full().w(relative(fraction)).bg(colors.primary)),
            )
            .when_some(detail, |view, detail| {
                view.child(div().text_xs().child(detail))
            })
    }

    fn render_analyzing_step(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = window.theme().colors;
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_4()
                    .w_full()
                    .max_w(px(520.))
                    .p_6()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.card)
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(if self.search.is_some() {
                                "正在查找并消音"
                            } else {
                                "查找并消音"
                            }),
                    )
                    .child(self.render_search_progress(window))
                    .when_some(self.search.as_ref(), |view, search| {
                        view.child(
                            Button::new("pause", "暂停分析")
                                .variant(ButtonVariant::Outline)
                                .disabled(search.paused.load(Ordering::Relaxed))
                                .on_click(cx.listener(|ui, _, _, cx| {
                                    if let Some(p) = &ui.search {
                                        p.paused.store(true, Ordering::Relaxed);
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .when(self.search.is_none(), |view| {
                        view.child(Button::new("back-to-keywords", "回到关键词").on_click(
                            cx.listener(|ui, _, window, cx| ui.edit_keywords(window, cx)),
                        ))
                    }),
            )
    }
}

impl Render for MutePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.media.is_none() {
            return self.render_import_step(window, cx).into_any_element();
        }
        if let Some(draft) = self.keyword_draft.as_ref() {
            return self
                .render_keyword_step(draft, window, cx)
                .into_any_element();
        }
        if !self.review_ready {
            return self.render_analyzing_step(window, cx).into_any_element();
        }
        let colors = window.theme().colors;
        let loaded = self.media.is_some();
        let unavailable = self.busy || !loaded;
        let duration = self.duration();
        let length = self.view_length();
        let preview_height = (window.viewport_size().height * 0.18).clamp(px(86.), px(174.));
        let start = self.view_start;
        let end = (start + length).min(duration);
        let cursor = self.cursor;
        let bounds_cache = self.bounds.clone();
        let waveform = self.waveform.clone();
        let marks: Vec<_> = self
            .hits
            .iter()
            .map(|hit| (hit.span, hit.precise))
            .collect();
        let applied = self.edits.applied.clone();
        let selected = self.selected;
        let draft_mute = selected.filter(|_| self.details_open).and_then(|index| {
            let hit = &self.hits[index];
            (hit.estimated && !self.span_is_muted(hit.span)).then_some(hit.span.for_mute())
        });
        let video = self.media.as_ref().is_some_and(|media| media.video);
        let track = canvas(
            move |bounds, _, _| {
                bounds_cache.set(bounds);
            },
            move |bounds, _, window, _| {
                let left = bounds.left();
                let top = bounds.top();
                let width = bounds.size.width;
                let height = bounds.size.height;
                let x = |time: u64| {
                    left + width
                        * (time.saturating_sub(start).min(length) as f64 / length as f64) as f32
                };
                let audio_top = top + if video { px(23.) } else { px(0.) };
                let mid = (audio_top + bounds.bottom()) / 2.;
                let mut rect = |x, y, w, h, color| {
                    window.paint_quad(fill(Bounds::new(point(x, y), size(w, h)), color))
                };
                rect(left, top, width, height, colors.muted);
                if video {
                    rect(left, top, width, px(21.), colors.secondary);
                }
                if loaded {
                    for span in applied.iter().chain(draft_mute.iter()) {
                        if span.start < end && span.end > start {
                            rect(
                                x(span.start),
                                audio_top,
                                (x(span.end) - x(span.start)).max(px(1.)),
                                bounds.bottom() - audio_top,
                                colors.chart_2.opacity(0.40),
                            );
                        }
                    }
                    if !waveform.is_empty() && duration > 0 {
                        let bins = waveform.len();
                        let from = (start as f64 * bins as f64 / duration as f64) as usize;
                        let to = ((end as f64 * bins as f64 / duration as f64).ceil() as usize)
                            .min(bins);
                        for (index, amp) in waveform.iter().enumerate().take(to).skip(from) {
                            let time = (index as u64 * duration / bins as u64).max(start);
                            let length =
                                (bounds.bottom() - audio_top) * (amp.sqrt() * 0.88).max(0.02);
                            rect(
                                x(time),
                                mid - length / 2.,
                                px(1.5),
                                length,
                                colors.chart_3.opacity(0.75),
                            );
                        }
                    }
                    for (index, &(span, precise)) in marks.iter().enumerate() {
                        if span.start < end && span.end > start {
                            let color = if Some(index) == selected {
                                colors.primary
                            } else if precise {
                                colors.chart_3
                            } else {
                                colors.chart_4
                            };
                            rect(
                                x(span.start),
                                bounds.bottom() - px(8.),
                                (x(span.end) - x(span.start)).max(px(2.)),
                                px(8.),
                                color.opacity(0.85),
                            );
                            if Some(index) == selected {
                                for boundary in [span.start, span.end] {
                                    if boundary >= start && boundary <= end {
                                        rect(
                                            x(boundary),
                                            audio_top,
                                            px(2.),
                                            bounds.bottom() - audio_top,
                                            color,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if cursor >= start && cursor <= end {
                        rect(x(cursor), top, px(2.), height, colors.destructive);
                    }
                }
            },
        )
        .size_full();

        let checked = self.hits.iter().filter(|hit| hit.checked).count();
        let pending = keyword_mute::merge(
            self.hits
                .iter()
                .filter(|hit| hit.checked)
                .map(|hit| hit.span.for_mute()),
        );
        let dirty = pending != self.edits.applied;
        let changes_pending = dirty && !self.edits.applied.is_empty();
        let file_name = self.media.as_ref().map(|media| {
            media
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .min_w_0()
            .px_4()
            .py_3()
            .bg(colors.card)
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("3 试听"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(file_name.unwrap_or_default()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .min_w_0()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .child(self.keywords.join("、")),
            )
            .child(
                Button::new("remove-media", "移除素材")
                    .variant(ButtonVariant::Ghost)
                    .disabled(self.busy)
                    .on_click(cx.listener(|ui, _, _, cx| {
                        ui.replace_media(None);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("edit-keywords", "编辑关键词")
                    .variant(ButtonVariant::Outline)
                    .disabled(unavailable || self.search.is_some())
                    .on_click(cx.listener(|ui, _, window, cx| ui.edit_keywords(window, cx))),
            )
            .child(
                Button::new("export", "导出成品")
                    .size(ButtonSize::Large)
                    .disabled(unavailable)
                    .on_click(cx.listener(|ui, _, _, cx| ui.export(cx))),
            )
            .when(self.details_open, |header| {
                header.child(
                    Button::new("close-details", "关闭详情")
                        .variant(ButtonVariant::Outline)
                        .on_click(cx.listener(|ui, _, _, cx| ui.set_details(false, cx))),
                )
            });
        let editor = div()
            .id("keyword-mute")
            .min_w_0()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .when(video && self.details_open, |view| {
                view.child(
                    div()
                        .w_full()
                        .h(preview_height)
                        .flex_none()
                        .rounded_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.muted)
                        .flex()
                        .items_center()
                        .justify_center()
                        .when_some(self.frame.clone(), |preview, frame| {
                            preview.child(
                                img(frame)
                                    .w_full()
                                    .h_full()
                                    .object_fit(gpui::ObjectFit::Contain),
                            )
                        }),
                )
            })
            .when(loaded, |view| {
                view.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.render_search_progress(window)),
                        )
                        .when_some(self.search.as_ref(), |row, search| {
                            row.child(
                                Button::new("pause", "暂停分析")
                                    .variant(ButtonVariant::Outline)
                                    .disabled(search.paused.load(Ordering::Relaxed))
                                    .on_click(cx.listener(|ui, _, _, cx| {
                                        if let Some(p) = &ui.search {
                                            p.paused.store(true, Ordering::Relaxed);
                                            cx.notify();
                                        }
                                    })),
                            )
                        }),
                )
            })
            .when(loaded, |editor| {
                editor
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(colors.card)
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .p_1()
                                    .rounded_md()
                                    .bg(colors.muted)
                                    .child(
                                        Button::new("play-original", "原声")
                                            .variant(
                                                if self.muted_playback || self.is_review_playback()
                                                {
                                                    ButtonVariant::Ghost
                                                } else {
                                                    ButtonVariant::Default
                                                },
                                            )
                                            .disabled(self.busy)
                                            .on_click(cx.listener(|ui, _, _, cx| {
                                                ui.set_playback_mode(false, cx)
                                            })),
                                    )
                                    .child(
                                        Button::new("play-muted", "消音")
                                            .variant(
                                                if self.muted_playback && !self.is_review_playback()
                                                {
                                                    ButtonVariant::Default
                                                } else {
                                                    ButtonVariant::Ghost
                                                },
                                            )
                                            .disabled(self.busy || self.edits.applied.is_empty())
                                            .on_click(cx.listener(|ui, _, _, cx| {
                                                ui.set_playback_mode(true, cx)
                                            })),
                                    ),
                            )
                            .child(
                                Button::new(
                                    "toggle-play",
                                    if self.playback.is_some() {
                                        "暂停"
                                    } else {
                                        "播放"
                                    },
                                )
                                .variant(ButtonVariant::Outline)
                                .disabled(self.busy)
                                .on_click(cx.listener(|ui, _, _, cx| ui.toggle_playback(cx))),
                            )
                            .child(clock(cursor))
                            .when(self.is_review_playback(), |bar| {
                                bar.child(
                                    div()
                                        .text_sm()
                                        .text_color(colors.muted_foreground)
                                        .child("正在试听预览消音"),
                                )
                            })
                            .child(div().flex_1())
                            .when(!self.details_open, |bar| {
                                bar.child(
                                    Button::new("toggle-details", "查看详情")
                                        .variant(ButtonVariant::Outline)
                                        .on_click(
                                            cx.listener(|ui, _, _, cx| ui.set_details(true, cx)),
                                        ),
                                )
                            })
                            .when(self.details_open, |bar| {
                                bar.child(
                                    Button::new("zoom-out", "缩小")
                                        .variant(ButtonVariant::Outline)
                                        .disabled(self.zoom == 1)
                                        .on_click(cx.listener(|ui, _, _, cx| {
                                            ui.zoom /= 2;
                                            ui.center_view(ui.cursor);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("zoom-in", "放大")
                                        .variant(ButtonVariant::Outline)
                                        .disabled(length <= 2_000)
                                        .on_click(cx.listener(|ui, _, _, cx| {
                                            ui.zoom *= 2;
                                            ui.center_view(ui.cursor);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .when(self.details_open, |details| {
                        details
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(colors.border)
                                    .px_2()
                                    .py_1()
                                    .bg(colors.card)
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .w(px(44.))
                                            .h(px(if video { 99. } else { 76. }))
                                            .text_sm()
                                            .text_color(colors.muted_foreground)
                                            .flex()
                                            .flex_col()
                                            .when(video, |labels| {
                                                labels.child(
                                                    div()
                                                        .h(px(23.))
                                                        .flex_none()
                                                        .flex()
                                                        .items_center()
                                                        .child("视频"),
                                                )
                                            })
                                            .child(
                                                div().flex_1().flex().items_center().child("音频"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("timeline")
                                            .flex_1()
                                            .h(px(if video { 99. } else { 76. }))
                                            .overflow_hidden()
                                            .rounded_md()
                                            .cursor_crosshair()
                                            .child(track)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    |ui, event: &gpui::MouseDownEvent, _, cx| {
                                                        let time = ui.time_at(event.position.x);
                                                        let tolerance = (ui.view_length() as f32
                                                            * 7.
                                                            / (ui.bounds.get().size.width / px(1.))
                                                                .max(1.))
                                                            as u64;
                                                        let edge = ui.selected.and_then(|index| {
                                                            let span = ui.hits[index].span;
                                                            let first = time.abs_diff(span.start);
                                                            let last = time.abs_diff(span.end);
                                                            if first.min(last) > tolerance {
                                                                None
                                                            } else if first <= last {
                                                                Some(Drag::Start(index))
                                                            } else {
                                                                Some(Drag::End(index))
                                                            }
                                                        });
                                                        let marker = ui
                                                            .hits
                                                            .iter()
                                                            .enumerate()
                                                            .filter(|(_, hit)| {
                                                                hit.span.start <= time
                                                                    && time < hit.span.end
                                                            })
                                                            .min_by_key(|(_, hit)| {
                                                                hit.span.end - hit.span.start
                                                            })
                                                            .map(|(index, _)| index);
                                                        if let Some(edge) = edge {
                                                            ui.stop();
                                                            ui.drag = Some(edge);
                                                        } else if let Some(index) = marker {
                                                            ui.select(index);
                                                            ui.load_frame(cx);
                                                        } else {
                                                            ui.seek(time);
                                                            ui.selected = None;
                                                            ui.sentence = None;
                                                            ui.drag = Some(Drag::Seek);
                                                        }
                                                        cx.notify();
                                                    },
                                                ),
                                            )
                                            .on_mouse_move(cx.listener(
                                                |ui, event: &gpui::MouseMoveEvent, _, cx| {
                                                    if ui.drag.is_some() {
                                                        ui.drag_to(ui.time_at(event.position.x));
                                                        cx.notify();
                                                    }
                                                },
                                            ))
                                            .on_mouse_up(
                                                MouseButton::Left,
                                                cx.listener(|ui, _, _, cx| {
                                                    ui.finish_drag(cx);
                                                }),
                                            )
                                            .on_mouse_up_out(
                                                MouseButton::Left,
                                                cx.listener(|ui, _, _, cx| {
                                                    ui.finish_drag(cx);
                                                }),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .flex_none()
                                    .px_2()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(clock(start))
                                    .child(clock(end)),
                            )
                    })
                    .when_some(selected.filter(|_| self.details_open), |view, index| {
                        let hit = &self.hits[index];
                        let span = hit.span;
                        view.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .flex_none()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(colors.card)
                                .child(div().text_sm().child(format!(
                                    "{} {} – {} · 消音从 {} 开始",
                                    if hit.estimated {
                                        "估计范围"
                                    } else if hit.precise {
                                        "命中"
                                    } else {
                                        "整句范围"
                                    },
                                    clock(span.start),
                                    clock(span.end),
                                    clock(span.for_mute().start),
                                )))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Button::new("detail-original", "听原声")
                                                .variant(ButtonVariant::Outline)
                                                .disabled(self.busy)
                                                .on_click(cx.listener(move |ui, _, _, cx| {
                                                    ui.play_detail_comparison(index, false, cx)
                                                })),
                                        )
                                        .child(
                                            Button::new("detail-muted", "听消音")
                                                .variant(ButtonVariant::Secondary)
                                                .disabled(self.busy)
                                                .on_click(cx.listener(move |ui, _, _, cx| {
                                                    ui.play_detail_comparison(index, true, cx)
                                                })),
                                        ),
                                )
                                .when(hit.estimated, |card| {
                                    card.child(self.estimated_hit_controls(index, cx))
                                }),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .rounded_md()
                            .overflow_hidden()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.card)
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_2()
                                    .px_3()
                                    .py_2()
                                    .border_b_1()
                                    .border_color(colors.border)
                                    .child(
                                        div()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_sm()
                                            .child("命中"),
                                    )
                                    .child(
                                        div().text_xs().text_color(colors.muted_foreground).child(
                                            format!("{} 处 · 已选 {checked}", self.hits.len()),
                                        ),
                                    )
                                    .child(
                                        div().text_xs().text_color(colors.chart_2).child(format!(
                                            "已消音 {} 段",
                                            self.edits.applied.len()
                                        )),
                                    )
                                    .child(div().flex_1())
                                    .child(
                                        Button::new(
                                            "apply",
                                            if self.edits.applied.is_empty() {
                                                "批量消音"
                                            } else {
                                                "更新消音"
                                            },
                                        )
                                        .variant(ButtonVariant::Secondary)
                                        .disabled(self.busy || !dirty)
                                        .on_click(
                                            cx.listener(|ui, _, _, cx| {
                                                ui.apply_checked();
                                                ui.status = "已更新消音区间".into();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new("undo", "撤销")
                                            .variant(ButtonVariant::Outline)
                                            .disabled(self.busy || !self.edits.can_undo())
                                            .on_click(cx.listener(|ui, _, _, cx| {
                                                ui.stop();
                                                ui.edits.undo();
                                                ui.refresh_result_order();
                                                if ui.edits.applied.is_empty() {
                                                    ui.muted_playback = false;
                                                }
                                                ui.status = "已撤销本次消音".into();
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .when(changes_pending, |view| {
                                view.child(
                                    div()
                                        .flex_none()
                                        .px_3()
                                        .py_1()
                                        .text_xs()
                                        .text_color(colors.chart_4)
                                        .child("勾选或边界有改动，点击「更新消音」以应用。"),
                                )
                            })
                            .child(self.render_hits(cx)),
                    )
            });
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|ui, _, window, cx| {
                    if ui.keyword_draft.is_none() && !ui.focus.is_focused(window) {
                        ui.focus(window);
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(|ui, event: &gpui::KeyDownEvent, window, cx| {
                if ui.keyword_draft.is_some()
                    || ui.busy
                    || ui.media.is_none()
                    || event.keystroke.key != "space"
                    || event.keystroke.modifiers.modified()
                {
                    return;
                }
                window.prevent_default();
                cx.stop_propagation();
                if !event.is_held {
                    ui.toggle_playback(cx);
                }
            }))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(loaded && self.details_open, |view| {
                        view.child(self.render_transcript(window, cx))
                    })
                    .child(editor),
            )
            .into_any_element()
    }
}
