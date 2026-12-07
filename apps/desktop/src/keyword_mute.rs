//! Mock recognizer output and edit decisions use half-open source milliseconds.
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Span {
    pub start: u64,
    pub end: u64,
}

#[derive(Clone)]
pub(crate) struct Hit {
    pub word: String,
    pub context: &'static str,
    pub span: Span,
    pub precise: bool,
    pub checked: bool,
}

pub(crate) const DEFAULT_WORDS: &str = "最低价";
const SENTENCE: &str = "这款今天全网最低价，点下方链接";
// Each timestamped character is part of the mock transcript. The overlap
// repeats an observation at identical source times, not a second utterance.
const ROWS: &[(&str, u64, u64, bool)] = &[
    (SENTENCE, 0, 3000, true),
    (SENTENCE, 0, 3000, true),
    ("最低价最低价", 3000, 4200, true),
    ("现在也是最低价", 5000, 6400, false),
];

pub(crate) fn search(words: &str, duration: u64) -> Vec<Hit> {
    let mut seen = BTreeSet::new();
    let mut hits = Vec::new();
    for &(context, start, end, precise) in ROWS {
        let count = context.chars().count() as u64;
        for word in words
            .split(|c: char| c.is_whitespace() || ",，、;；".contains(c))
            .filter(|s| !s.is_empty())
        {
            for (byte, _) in context.match_indices(word) {
                let offset = context[..byte].chars().count() as u64;
                let span = if precise {
                    Span {
                        start: start + offset * 200,
                        end: start + (offset + word.chars().count() as u64).min(count) * 200,
                    }
                } else {
                    Span { start, end }
                };
                if span.end <= duration && seen.insert((span, word)) {
                    hits.push(Hit {
                        word: word.into(),
                        context,
                        span,
                        precise,
                        checked: precise,
                    });
                }
            }
        }
    }
    hits.sort_by_key(|h| h.span);
    hits
}

#[derive(Default)]
pub(crate) struct Edits {
    pub applied: Vec<Span>,
    history: Vec<Vec<Span>>,
}

impl Edits {
    pub fn apply(&mut self, additions: impl Iterator<Item = Span>) {
        let next = merge(self.applied.iter().copied().chain(additions));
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
    fn mock_review_and_history() {
        let hits = search("最低价，最低价", 8000);
        assert_eq!(hits.len(), 4);
        assert_eq!(
            hits[0].span,
            Span {
                start: 1200,
                end: 1800
            }
        );
        assert_eq!(hits[1].span.end, hits[2].span.start);
        assert!(!hits[3].checked);
        assert!(search("不存在", 8000).is_empty());
        let mut edits = Edits::default();
        edits.apply(hits.iter().filter(|h| h.checked).map(|h| h.span));
        let batch = edits.applied.clone();
        assert_eq!(batch.len(), 2);
        edits.apply(hits.iter().map(|h| h.span));
        edits.undo();
        assert_eq!(edits.applied, batch);
        edits.apply(batch.into_iter());
        edits.undo();
        assert!(edits.applied.is_empty());
    }
}
