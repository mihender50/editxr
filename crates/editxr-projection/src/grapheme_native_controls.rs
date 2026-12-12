//! Test-only observations and adversarial controls; never linked in production.
use super::*;
use std::cell::RefCell;
use unicode_segmentation::UnicodeSegmentation;

std::thread_local! {
    static LOADS: RefCell<Vec<(usize, usize, usize)>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn record_window(start: usize, end: usize, len: usize) {
    LOADS.with(|loads| loads.borrow_mut().push((start, end, len)));
}

fn take_loads() -> Vec<(usize, usize, usize)> {
    LOADS.with(|loads| std::mem::take(&mut *loads.borrow_mut()))
}

fn scalar(value: u32) -> char {
    char::from_u32(value).expect("fixture scalar")
}

fn document(text: &str) -> DocumentRope {
    DocumentRope::from_bytes(text.as_bytes()).expect("valid fixture")
}

fn boundaries(text: &str) -> Vec<usize> {
    let mut result: Vec<usize> = text.grapheme_indices(true).map(|(n, _)| n).collect();
    if result.first().copied() != Some(0) {
        result.insert(0, 0);
    }
    if result.last().copied() != Some(text.len()) {
        result.push(text.len());
    }
    result
}

#[derive(Default)]
struct Stats {
    steps: usize,
    pre_context: usize,
    forward: usize,
    backward: usize,
}

fn drive(
    label: &str,
    source: &DocumentRope,
    offset: usize,
    query: Query,
    budget: usize,
) -> (Answer, Stats) {
    take_loads();
    let mut search =
        GraphemeSearch::with_window_bytes(source, offset, query, budget).expect("valid search");
    let mut stats = Stats::default();
    for _ in 0..200_000 {
        let action = search.action;
        let cursor_before = search.cursor.cur_cursor();
        let result = search.step().expect("search succeeds");
        stats.steps += 1;
        let loads = take_loads();
        match action {
            Action::LoadForward(start) => {
                stats.forward += 1;
                assert_eq!(loads.len(), 1, "one forward window per step");
                assert_eq!(loads[0].0, start);
            }
            Action::LoadBackward(end) => {
                stats.backward += 1;
                assert_eq!(loads.len(), 1, "one backward window per step");
                assert_eq!(loads[0].1, end);
            }
            Action::SupplyPreContext(end) => {
                stats.pre_context += 1;
                assert_eq!(loads.len(), 1, "one context window per step");
                assert_eq!(
                    loads[0].1, end,
                    "actual pre-context endpoint must match request"
                );
                assert_eq!(
                    search.cursor.cur_cursor(),
                    cursor_before,
                    "context supply must not move the query cursor"
                );
            }
            Action::Evaluate | Action::Finished(_) => {
                assert_eq!(loads, [] as [(usize, usize, usize); 0]);
            }
        }
        for &(start, end, len) in &loads {
            assert!(start < end && end <= source.len_bytes());
            assert_eq!(end - start, len);
            assert!(len <= budget && len <= MAX_WINDOW_BYTES);
            assert!(source.is_char_boundary(start) && source.is_char_boundary(end));
        }
        if let Some(window) = &search.window {
            assert!(window.text.len() <= budget);
            assert_eq!(window.end - window.start, window.text.len());
        }
        eprintln!("GKTRACE label={label} step={} action={action:?} cursor_before={cursor_before} cursor_after={} loads={loads:?} result={result:?}",
                  stats.steps, search.cursor.cur_cursor());
        if let Step::Ready(answer) = result {
            for _ in 0..3 {
                assert_eq!(
                    search.step().expect("finished is stable"),
                    Step::Ready(answer)
                );
                assert_eq!(
                    take_loads(),
                    [] as [(usize, usize, usize); 0],
                    "Ready cannot reload source"
                );
            }
            return (answer, stats);
        }
    }
    panic!("test-only progress guard exhausted: {label}");
}

#[test]
fn native_ri_next_previous_across_many_windows() {
    let text = scalar(0x1f1fa).to_string().repeat(257);
    let source = document(&text);
    let expected = boundaries(&text);
    for budget in [4, 7, 64] {
        for offset in [4 * 63, 4 * 64, 4 * 127, 4 * 128, 4 * 255] {
            let next = expected.iter().copied().find(|n| *n > offset);
            let previous = expected.iter().copied().rev().find(|n| *n < offset);
            assert_eq!(
                drive("ri-next", &source, offset, Query::Next, budget).0,
                Answer::Next(next)
            );
            assert_eq!(
                drive("ri-previous", &source, offset, Query::Previous, budget).0,
                Answer::Previous(previous)
            );
        }
    }
    let (_, stats) = drive("ri-context", &source, 4 * 255, Query::IsBoundary, 64);
    assert!(
        stats.pre_context > 1,
        "must actually supply multiple context windows"
    );
}

#[test]
fn native_seam_reset_must_not_skip_first_ri_pair() {
    let text = scalar(0x1f1fa).to_string().repeat(3);
    let source = document(&text);
    assert_eq!(boundaries(&text), vec![0, 8, 12]);
    let (answer, stats) = drive("reset-discriminator", &source, 0, Query::Next, 4);
    assert_eq!(
        answer,
        Answer::Next(Some(8)),
        "seam reset must not skip the first RI pair boundary at byte 8"
    );
    assert!(stats.forward >= 2);
}

#[test]
fn native_long_extend_before_zwj_context() {
    let text = format!(
        "{}{}{}{}",
        scalar(0x1f469),
        scalar(0x301).to_string().repeat(40_000),
        scalar(0x200d),
        scalar(0x1f52c)
    );
    assert_eq!(boundaries(&text), vec![0, text.len()]);
    let source = document(&text);
    let before_last = text.len() - 4;
    assert_eq!(
        drive("zwj-next", &source, 0, Query::Next, 256).0,
        Answer::Next(Some(text.len()))
    );
    assert_eq!(
        drive("zwj-previous", &source, text.len(), Query::Previous, 256).0,
        Answer::Previous(Some(0))
    );
    let (answer, stats) = drive("zwj-context", &source, before_last, Query::IsBoundary, 256);
    assert_eq!(answer, Answer::IsBoundary(false));
    assert!(stats.pre_context > 1);
}

#[test]
fn native_long_indic_linker_context() {
    // Devanagari KA, VIRAMA, combining acute marks, KA: GB9c conjunct.
    let text = format!(
        "{}{}{}{}",
        scalar(0x915),
        scalar(0x94d),
        scalar(0x301).to_string().repeat(40_000),
        scalar(0x915)
    );
    assert_eq!(
        boundaries(&text),
        vec![0, text.len()],
        "fixture must be one GB9c EGC"
    );
    let source = document(&text);
    assert_eq!(
        drive("indic-next", &source, 0, Query::Next, 256).0,
        Answer::Next(Some(text.len()))
    );
    assert_eq!(
        drive("indic-previous", &source, text.len(), Query::Previous, 256).0,
        Answer::Previous(Some(0))
    );
    let (answer, stats) = drive(
        "indic-context",
        &source,
        text.len() - 3,
        Query::IsBoundary,
        256,
    );
    assert_eq!(answer, Answer::IsBoundary(false));
    assert!(stats.pre_context > 1);
}

#[test]
fn native_four_byte_and_default_budget_ready_and_rejection() {
    let text = format!("a{}z", scalar(0x301).to_string().repeat(40_000));
    let source = document(&text);
    let cluster_end = text.len() - 1;
    for budget in [4, MAX_WINDOW_BYTES] {
        assert_eq!(
            drive("budget-next", &source, 0, Query::Next, budget).0,
            Answer::Next(Some(cluster_end))
        );
        assert_eq!(
            drive(
                "budget-previous",
                &source,
                cluster_end,
                Query::Previous,
                budget
            )
            .0,
            Answer::Previous(Some(0))
        );
    }
    // Exercise new(), not merely the equivalent explicit cap.
    let mut default = GraphemeSearch::new(&source, 0, Query::Next).expect("default");
    assert_eq!(default.window_bytes, MAX_WINDOW_BYTES);
    assert_eq!(default.step().expect("default load"), Step::Pending);
    let loads = take_loads();
    assert_eq!(loads.len(), 1);
    assert!(loads[0].2 <= MAX_WINDOW_BYTES);
    assert!(matches!(
        GraphemeSearch::with_window_bytes(&source, 0, Query::Next, MAX_WINDOW_BYTES + 1),
        Err(KernelError::InvalidWindowBudget { .. })
    ));
    for query in [Query::Next, Query::Previous, Query::IsBoundary] {
        let empty = document("");
        drive("empty-ready", &empty, 0, query, 4);
    }
}

#[test]
fn native_records_physical_chunks_and_internal_egc_seam() {
    let text = format!(
        "{}e{}z",
        "a".repeat(4090),
        scalar(0x301).to_string().repeat(6000)
    );
    let source = document(&text);
    let mut start = 0;
    let mut selected = None;
    for bytes in source
        .byte_chunks(0..source.len_bytes())
        .expect("physical chunks")
    {
        let end = start + bytes.len();
        eprintln!("GKPHYSICAL start={start} end={end} len={}", bytes.len());
        if end > 4090 && end < text.len() - 1 && selected.is_none() {
            selected = Some(end);
        }
        start = end;
    }
    assert_eq!(start, source.len_bytes());
    let seam = selected.expect("must discover a physical seam inside the EGC");
    assert!(!boundaries(&text).contains(&seam));
    eprintln!(
        "GKPHYSICAL_SELECTED seam={seam} cluster_start=4090 cluster_end={}",
        text.len() - 1
    );
    assert_eq!(
        drive("physical-seam", &source, seam, Query::IsBoundary, 64).0,
        Answer::IsBoundary(false)
    );
}
