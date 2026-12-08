//! Speech timestamps and edit decisions use half-open source milliseconds.
use serde_json::Value;
use std::ops::Range;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Span {
    pub start: u64,
    pub end: u64,
}

pub(crate) const MUTE_LEAD_MS: u64 = 200;

impl Span {
    pub fn for_mute(self) -> Self {
        Self {
            start: self.start.saturating_sub(MUTE_LEAD_MS),
            end: self.end,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Hit {
    pub word: String,
    pub span: Span,
    pub precise: bool,
    pub estimated: bool,
    pub checked: bool,
    pub occurrences: Vec<TextOccurrence>,
}

#[derive(Clone)]
pub(crate) struct TextOccurrence {
    pub segment: usize,
    pub range: Range<usize>,
}

pub(crate) struct Segment {
    pub text: String,
    pub span: Span,
    tokens: Vec<(String, Option<Span>)>,
}

fn offsets(value: &Value, origin: u64, duration: u64) -> Option<Span> {
    let start = origin
        .checked_add(value["offsets"]["from"].as_u64()?)?
        .min(duration);
    let end = origin
        .checked_add(value["offsets"]["to"].as_u64()?)?
        .min(duration);
    (start < end).then_some(Span { start, end })
}

// whisper.cpp can split a Chinese character across byte tokens. Its JSON
// writer emits each token verbatim, so preserve those bytes until they can
// be joined with adjacent tokens and decoded as one character.
const BYTE_ESCAPE: u32 = 0xF0000;

pub(crate) fn decode_transcript(bytes: &[u8]) -> serde_json::Result<Value> {
    let mut json = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        json.push_str(chunk.valid());
        for byte in chunk.invalid() {
            json.push(char::from_u32(BYTE_ESCAPE + u32::from(*byte)).unwrap());
        }
    }
    serde_json::from_str(&json)
}

fn aligned_tokens(
    item: &Value,
    origin: u64,
    segment: Span,
    available_until: u64,
) -> Vec<(String, Option<Span>)> {
    let mut joined = Vec::<(String, Option<u64>)>::new();
    let mut pending = Vec::new();
    let mut start_time = None;
    for token in item["tokens"].as_array().into_iter().flatten() {
        let Some(text) = token["text"].as_str() else {
            continue;
        };
        if text.starts_with("[_") || text.starts_with("<|") {
            continue;
        }
        if pending.is_empty() {
            start_time = token["t_dtw"]
                .as_f64()
                .filter(|time| *time >= 0.)
                .and_then(|time| origin.checked_add((time * 10.).round() as u64));
        }
        for ch in text.chars() {
            let code = u32::from(ch);
            if (BYTE_ESCAPE..BYTE_ESCAPE + 256).contains(&code) {
                pending.push((code - BYTE_ESCAPE) as u8);
            } else {
                let mut utf8 = [0; 4];
                pending.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
            }
        }
        if let Ok(text) = std::str::from_utf8(&pending) {
            joined.push((text.to_owned(), start_time));
            pending.clear();
        }
    }

    (0..joined.len())
        .map(|index| {
            let (text, start) = &joined[index];
            let end = match joined.get(index + 1) {
                Some((_, next)) => *next,
                None => Some(segment.end),
            };
            let span = start.zip(end).and_then(|(start, end)| {
                let end = end.min(available_until);
                (start < end
                    && start >= segment.start.saturating_sub(300)
                    && end <= segment.end.saturating_add(300))
                .then_some(Span { start, end })
            });
            (text.clone(), span)
        })
        .collect()
}

pub(crate) fn segments(json: &Value, origin: u64, duration: u64) -> Result<Vec<Segment>, String> {
    let items = json["transcription"]
        .as_array()
        .ok_or("识别结果缺少转录数据")?;
    Ok(items
        .iter()
        .filter_map(|item| {
            let span = offsets(item, origin, duration)?;
            let text = item["text"].as_str()?.trim().to_owned();
            Some(Segment {
                text,
                span,
                tokens: aligned_tokens(item, origin, span, duration),
            })
        })
        .collect())
}

pub(crate) fn words(input: &str) -> Vec<String> {
    let mut words: Vec<_> = input
        .split(|c: char| c.is_whitespace() || ",，、;；".contains(c))
        .map(str::to_lowercase)
        .filter(|word| !word.is_empty())
        .collect();
    words.sort_unstable();
    words.dedup();
    words
}

impl Segment {
    fn token_ranges(&self) -> Option<Vec<(Range<usize>, Option<Span>)>> {
        let mut transcript = String::new();
        let mut tokens = Vec::new();
        for (token, span) in &self.tokens {
            let start = transcript.len();
            transcript.push_str(token);
            tokens.push((start..transcript.len(), *span));
        }
        if transcript.trim() != self.text {
            return None;
        }
        let leading = transcript.len() - transcript.trim_start().len();
        for (range, _) in &mut tokens {
            range.start = range.start.saturating_sub(leading).min(self.text.len());
            range.end = range.end.saturating_sub(leading).min(self.text.len());
        }
        Some(tokens)
    }

    fn bounds_for_text(
        &self,
        range: &Range<usize>,
        tokens: &[(Range<usize>, Option<Span>)],
    ) -> Option<Span> {
        let (first, first_time) = tokens
            .iter()
            .find(|(candidate, _)| candidate.contains(&range.start))?;
        let (last, last_time) = tokens
            .iter()
            .find(|(candidate, _)| candidate.contains(&(range.end - 1)))?;
        let first_time = (*first_time)?;
        let last_time = (*last_time)?;
        if !self.text[first.start..range.start].trim().is_empty() || range.end != last.end {
            return None;
        }
        let span = Span {
            start: first_time.start,
            end: last_time.end,
        };
        (span.start < span.end).then_some(span)
    }
}

pub(crate) fn find(words: &[String], segments: &[Segment]) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let tokens = segment.token_ranges();
        let mut lower = String::new();
        let mut offsets = Vec::new();
        for (start, ch) in segment.text.char_indices() {
            offsets.push((lower.len(), start));
            lower.extend(ch.to_lowercase());
        }
        offsets.push((lower.len(), segment.text.len()));
        let original_offset = |byte| {
            offsets
                .binary_search_by_key(&byte, |&(lower, _)| lower)
                .ok()
                .map(|index| offsets[index].1)
        };
        for word in words {
            for (start, matched) in lower.match_indices(word) {
                let end = start + matched.len();
                let (Some(original_start), Some(original_end)) =
                    (original_offset(start), original_offset(end))
                else {
                    continue;
                };
                let occurrence = TextOccurrence {
                    segment: index,
                    range: original_start..original_end,
                };
                let boundaries = tokens
                    .as_ref()
                    .and_then(|tokens| segment.bounds_for_text(&occurrence.range, tokens));
                let span = boundaries.unwrap_or(segment.span);
                let precise = boundaries.is_some_and(|span| {
                    span.start >= segment.span.start && span.end <= segment.span.end
                });
                let hit = Hit {
                    word: word.clone(),
                    span,
                    precise,
                    estimated: boundaries.is_some() && !precise,
                    checked: precise,
                    occurrences: vec![occurrence.clone()],
                };
                let duplicate = hits.iter_mut().find(|other| {
                    let overlap = other
                        .span
                        .end
                        .min(span.end)
                        .saturating_sub(other.span.start.max(span.start));
                    other.word == *word
                        && !other
                            .occurrences
                            .iter()
                            .any(|match_| match_.segment == index)
                        && (other.span == span
                            || (other.precise
                                && precise
                                && overlap * 2
                                    > (other.span.end - other.span.start)
                                        .max(span.end - span.start)))
                });
                if let Some(other) = duplicate {
                    other.occurrences.push(occurrence);
                } else {
                    hits.push(hit);
                }
            }
        }
    }
    hits.sort_by_key(|hit| hit.span);
    hits
}

#[derive(Default)]
pub(crate) struct Edits {
    pub applied: Vec<Span>,
    history: Vec<Vec<Span>>,
}

impl Edits {
    pub fn previewing(&self, span: Span) -> Vec<Span> {
        merge(
            self.applied
                .iter()
                .copied()
                .chain(std::iter::once(span.for_mute())),
        )
    }

    pub fn apply(&mut self, additions: impl Iterator<Item = Span>) {
        let next = merge(additions);
        if next != self.applied {
            self.history
                .push(std::mem::replace(&mut self.applied, next));
        }
    }
    pub fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }
    pub fn undo(&mut self) {
        if let Some(previous) = self.history.pop() {
            self.applied = previous;
        }
    }
}

pub(crate) fn merge(spans: impl Iterator<Item = Span>) -> Vec<Span> {
    let mut sorted: Vec<_> = spans.collect();
    sorted.sort_unstable();
    let mut result: Vec<Span> = Vec::new();
    for span in sorted {
        if let Some(last) = result.last_mut().filter(|last| span.start <= last.end) {
            last.end = last.end.max(span.end);
        } else {
            result.push(span);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_lead_clamps_at_start_and_merges_overlaps() {
        let spans = [
            Span {
                start: 80,
                end: 280,
            },
            Span {
                start: 420,
                end: 640,
            },
            Span {
                start: 1000,
                end: 1300,
            },
        ];
        assert_eq!(
            merge(spans.into_iter().map(Span::for_mute)),
            [
                Span { start: 0, end: 640 },
                Span {
                    start: 800,
                    end: 1300
                }
            ],
        );
    }

    #[test]
    fn repeated_words_link_to_their_own_text_and_time() {
        let transcript = serde_json::json!({
            "transcription": [{
                "offsets": {"from": 0, "to": 1600},
                "text": " 大米，大米。",
                "tokens": [
                    {"text": " 大", "t_dtw": 10},
                    {"text": "米", "t_dtw": 30},
                    {"text": "，", "t_dtw": 50},
                    {"text": "大米", "t_dtw": 90},
                    {"text": "。", "t_dtw": 130}
                ]
            }]
        });
        let sentences = segments(&transcript, 0, 1600).unwrap();
        let hits = find(&words("大米"), &sentences);
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].span,
            Span {
                start: 100,
                end: 500
            }
        );
        assert_eq!(
            hits[1].span,
            Span {
                start: 900,
                end: 1300
            }
        );
        assert_eq!(hits[0].occurrences[0].range, 0..6);
        assert_eq!(hits[1].occurrences[0].range, 9..15);
    }

    #[test]
    fn two_coarse_hits_in_one_sentence_keep_separate_highlights() {
        let transcript = serde_json::json!({
            "transcription": [{
                "offsets": {"from": 0, "to": 2000},
                "text": "大米，大米。"
            }]
        });
        let sentences = segments(&transcript, 0, 2000).unwrap();
        let hits = find(&words("大米"), &sentences);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].span, hits[1].span);
        assert_eq!(hits[0].occurrences[0].range, 0..6);
        assert_eq!(hits[1].occurrences[0].range, 9..15);
    }

    #[test]
    fn slightly_late_word_boundary_keeps_a_reviewable_estimate() {
        let transcript = serde_json::json!({
            "transcription": [{
                "offsets": {"from": 0, "to": 8000},
                "text": "这里的小麦。",
                "tokens": [
                    {"text": "这里的", "t_dtw": 705},
                    {"text": "小", "t_dtw": 762},
                    {"text": "麦", "t_dtw": 776},
                    {"text": "。", "t_dtw": 810},
                ]
            }]
        });
        let sentences = segments(&transcript, 0, 9000).unwrap();
        let hits = find(&words("小麦"), &sentences);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].estimated && !hits[0].precise && !hits[0].checked);
        assert_eq!(
            hits[0].span,
            Span {
                start: 7620,
                end: 8100
            }
        );
    }

    #[test]
    fn interval_merge_and_undo() {
        let mut edits = Edits::default();
        edits.apply(
            [
                Span {
                    start: 1000,
                    end: 2000,
                },
                Span {
                    start: 1800,
                    end: 2400,
                },
            ]
            .into_iter(),
        );
        assert_eq!(
            edits.applied,
            vec![Span {
                start: 1000,
                end: 2400
            }]
        );
        edits.apply(std::iter::empty());
        edits.undo();
        assert_eq!(
            edits.applied,
            vec![Span {
                start: 1000,
                end: 2400
            }]
        );
        edits.undo();
        assert!(edits.applied.is_empty());
    }
}
