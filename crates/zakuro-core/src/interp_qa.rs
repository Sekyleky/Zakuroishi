//! QA builds only: where the guest code the interpreter runs despite a
//! library is, as numbers, to tell changed functions from missing code.

use std::collections::BTreeMap;

use recomp_abi::{CodeHash, Origin, Piece, Run};

/// bytes of code missing from the library that one bucket covers.
const BUCKET: u32 = 256;
/// buckets and changed functions told apart, the rest counted together.
const BUCKETS: usize = 1024;
/// lines of each report.
const TOP: usize = 12;

/// a stretch of a changed function's code, and where the function starts.
#[derive(Debug, PartialEq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub function: u32,
}

/// the code of the functions whose bytes are not what they were made from.
pub fn stale(pieces: &[Piece], functions: &[Origin], runs: &[Run], mut read: impl FnMut(u32, &mut [u8])) -> Vec<Span> {
    let changed: Vec<bool> = pieces
        .iter()
        .map(|piece| {
            let mut code = vec![0; (piece.end - piece.start) as usize];
            read(piece.start, &mut code);
            let mut hash = CodeHash::default();
            hash.add(&code);
            hash.value() != piece.hash
        })
        .collect();
    let mut spans = Vec::new();
    for function in functions {
        let runs = &runs[function.first as usize..(function.first + function.count) as usize];
        if runs.iter().any(|run| changed[run.first as usize..run.end as usize].contains(&true)) {
            spans.extend(runs.iter().map(|run| Span {
                start: pieces[run.first as usize].start,
                end: pieces[run.end as usize - 1].end,
                function: function.start,
            }));
        }
    }
    spans
}

/// why an instruction was interpreted: its function changed, the library has
/// no code there, or it has but the budget did not cover the block.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Why {
    Changed,
    Missing,
}

#[derive(Default)]
pub struct Counter {
    stale: Vec<Span>,
    counts: BTreeMap<(Why, u32), u64>,
    changed: u64,
    missing: u64,
    budget: u64,
    other: u64,
    /// the pc a block the budget did not cover goes on at.
    declined: Option<u32>,
}

impl Counter {
    pub fn set_stale(&mut self, stale: Vec<Span>) {
        self.stale = stale;
    }

    /// the library handed an instruction at pc to the interpreter step,
    /// has_code saying whether it has code starting there.
    pub fn record(&mut self, pc: u32, thumb: bool, has_code: bool) {
        let at = pc & !1;
        let next = at.wrapping_add(if thumb { 2 } else { 4 });
        let key = if let Some(span) = self.stale.iter().find(|span| (span.start..span.end).contains(&at)) {
            self.changed += 1;
            (Why::Changed, span.function)
        } else if has_code || self.declined == Some(at) {
            self.budget += 1;
            self.declined = Some(next);
            return;
        } else {
            self.missing += 1;
            (Why::Missing, at & !(BUCKET - 1))
        };
        self.declined = None;
        if self.counts.len() < BUCKETS || self.counts.contains_key(&key) {
            *self.counts.entry(key).or_insert(0) += 1;
        } else {
            self.other += 1;
        }
    }

    /// the counts since the last report, the largest first, and starts over.
    pub fn report(&mut self) -> Vec<String> {
        let mut lines = vec![format!(
            "qa interp changed={} missing={} budget={} other={} stale_spans={}",
            self.changed, self.missing, self.budget, self.other, self.stale.len()
        )];
        let mut top: Vec<_> = std::mem::take(&mut self.counts).into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for ((why, at), count) in top.into_iter().take(TOP) {
            let bytes: u32 = match why {
                Why::Changed => self.stale.iter().filter(|span| span.function == at).map(|span| span.end - span.start).sum(),
                Why::Missing => BUCKET,
            };
            lines.push(format!("qa interp {why:?} {at:08X} bytes={bytes} count={count}"));
        }
        (self.changed, self.missing, self.budget, self.other) = (0, 0, 0, 0);
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(bytes: &[u8]) -> u64 {
        let mut hash = CodeHash::default();
        hash.add(bytes);
        hash.value()
    }

    #[test]
    fn a_changed_byte_names_every_function_holding_it_and_no_other() {
        let pieces = [(0x10, 0x20), (0x20, 0x28)].map(|(start, end)| Piece { start, end, hash: hash(&vec![0; (end - start) as usize]) });
        let runs = [Run { first: 0, end: 2 }, Run { first: 0, end: 1 }];
        let functions = [Origin { first: 0, count: 1, start: 0x10 }, Origin { first: 1, count: 1, start: 0x14 }];
        let spans = stale(&pieces, &functions, &runs, |address, out| {
            out.fill(0);
            if address == 0x20 {
                out[0] = 1;
            }
        });
        assert_eq!(spans, [Span { start: 0x10, end: 0x28, function: 0x10 }]);
    }

    #[test]
    fn interpreted_code_is_told_apart_and_a_report_starts_over() {
        let mut counter = Counter::default();
        counter.set_stale(vec![Span { start: 0x1000, end: 0x1040, function: 0x1000 }]);
        counter.record(0x1004, false, false);
        counter.record(0x1008, false, false);
        counter.record(0x2004, false, false);
        // a block the budget did not cover, and the rest of it
        counter.record(0x3000, false, true);
        counter.record(0x3004, false, false);
        let lines = counter.report();
        assert_eq!(lines[0], "qa interp changed=2 missing=1 budget=2 other=0 stale_spans=1");
        assert_eq!(lines[1], "qa interp Changed 00001000 bytes=64 count=2");
        assert_eq!(lines[2], "qa interp Missing 00002000 bytes=256 count=1");
        assert_eq!(counter.report().len(), 1);
    }

    #[test]
    fn buckets_are_capped() {
        let mut counter = Counter::default();
        for i in 0..BUCKETS as u32 + 5 {
            counter.record(i * BUCKET, false, false);
        }
        assert_eq!(counter.counts.len(), BUCKETS);
        assert_eq!(counter.other, 5);
    }
}
