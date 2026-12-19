//! KG-02 (#1420) tests: Markdown compiled into incremental, source-linked graph records.
//!
//! Roadmap item with no `F-` contract in spec v3.0; the requirement-to-test
//! map lives in `docs/architecture/kg-markdown-records.md`.

use crate::front_matter::FrontMatterFormat;
use crate::kg_records::{
    compile, Applied, CompiledDocument, Coverage, CoverageIssue, GraphStore, KgLimits, LinkTarget,
    RecordKind, SourceRecord, SourceRevision, Stale,
};

fn doc(path: &str, revision: u64, text: &str) -> CompiledDocument {
    compile(
        &SourceRevision {
            path,
            revision,
            scope: "docs",
            bytes: text.as_bytes(),
        },
        &KgLimits::default(),
    )
}

fn scoped(path: &str, revision: u64, scope: &str, text: &str) -> CompiledDocument {
    compile(
        &SourceRevision {
            path,
            revision,
            scope,
            bytes: text.as_bytes(),
        },
        &KgLimits::default(),
    )
}

fn link_targets(d: &CompiledDocument) -> Vec<String> {
    d.records
        .iter()
        .filter_map(|r| match &r.kind {
            RecordKind::Link { target, .. } => Some(format!("{target:?}")),
            _ => None,
        })
        .collect()
}

fn shape(d: &CompiledDocument) -> Vec<(String, RecordKind)> {
    d.records
        .iter()
        .map(|r| (r.id.clone(), r.kind.clone()))
        .collect()
}

fn local(path: Option<&str>, fragment: Option<&str>) -> LinkTarget {
    LinkTarget::Local {
        path: path.map(str::to_owned),
        fragment: fragment.map(str::to_owned),
    }
}

const SAMPLE: &str = "---\ntitle: Login flow\ntype: requirement\n---\n# Login\n\nSee [the spec](b.md#auth) and [site](https://example.com) and [top](#login).\n\n```md\nAn example: [not a link](c.md)\n```\n\nInline `[code](c.md)` is not a link either.\n\n    [indented](c.md)\n\n<div>\n[html](c.md)\n</div>\n\nSetext\n------\n";

// --- R1 ------------------------------------------------------------------------------------

// traceability: untraced - roadmap KG-02-R1 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r1_records_carry_revision_scope_and_canonical_spans_and_skip_code_examples() {
    let d = doc("docs/a.md", 7, SAMPLE);
    assert_eq!(d.coverage, Coverage::Complete);
    assert!(d
        .records
        .iter()
        .all(|r| r.revision == 7 && r.scope == "docs" && r.path == "docs/a.md"));
    let kinds: Vec<&RecordKind> = d.records.iter().map(|r| &r.kind).collect();
    assert_eq!(kinds[0], &RecordKind::Document);
    assert!(kinds.contains(&&RecordKind::FrontMatter {
        format: FrontMatterFormat::Yaml
    }));
    assert!(kinds.contains(&&RecordKind::Property {
        key: "title".into(),
        value: "Login flow".into()
    }));
    assert!(kinds.contains(&&RecordKind::TypeDecl {
        type_name: "requirement".into()
    }));
    let heads: Vec<(u8, &str, &str)> = d
        .headings()
        .iter()
        .map(|r| match &r.kind {
            RecordKind::Heading {
                level,
                title,
                anchor,
            } => (*level, title.as_str(), anchor.as_str()),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(heads, vec![(1, "Login", "login"), (2, "Setext", "setext")]);
    assert_eq!(
        link_targets(&d),
        vec![
            format!("{:?}", local(Some("docs/b.md"), Some("auth"))),
            format!("{:?}", LinkTarget::Web("https://example.com".into())),
            format!("{:?}", LinkTarget::Anchor("login".into())),
        ],
        "fenced, inline-code, indented-code and HTML examples create no links"
    );
    for r in &d.records {
        let text = &SAMPLE[r.span.start..r.span.end];
        match &r.kind {
            RecordKind::Document => assert_eq!(text, SAMPLE),
            RecordKind::Heading { title, .. } => assert!(text.contains(title.as_str()), "{text:?}"),
            RecordKind::Link { text: t, .. } => assert!(text.starts_with(&format!("[{t}]("))),
            RecordKind::FrontMatter { .. } => {
                assert!(text.starts_with("---\n") && text.ends_with("---\n"));
            }
            RecordKind::Property { key, .. } => assert!(text.starts_with(key.as_str())),
            RecordKind::TypeDecl { .. } => assert!(text.starts_with("type:")),
        }
    }
    let ids: std::collections::BTreeSet<&str> = d.records.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids.len(), d.records.len(), "record ids are unique");
    assert_eq!(doc("docs/a.md", 7, SAMPLE), d, "deterministic");
}

// traceability: untraced - roadmap KG-02-R1 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r1_bom_and_crlf_spans_index_the_canonical_bom_free_text() {
    let lf = SAMPLE.to_owned();
    let crlf = SAMPLE.replace('\n', "\r\n");
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(crlf.as_bytes());
    let a = doc("docs/a.md", 1, &lf);
    let b = doc("docs/a.md", 1, &crlf);
    let c = compile(
        &SourceRevision {
            path: "docs/a.md",
            revision: 1,
            scope: "docs",
            bytes: &bom,
        },
        &KgLimits::default(),
    );
    assert!(!a.bom && !b.bom && c.bom);
    assert_eq!(c.original_len, bom.len());
    let kinds = |d: &CompiledDocument| d.records.iter().map(|r| r.kind.clone()).collect::<Vec<_>>();
    assert_eq!(kinds(&a), kinds(&b), "CRLF compiles to the same records");
    assert_eq!(kinds(&b), kinds(&c), "a BOM compiles to the same records");
    assert_eq!(
        b.records.iter().map(|r| r.span).collect::<Vec<_>>(),
        c.records.iter().map(|r| r.span).collect::<Vec<_>>(),
        "spans exclude the BOM"
    );
    for r in &c.records {
        let text = &crlf[r.span.start..r.span.end];
        if let RecordKind::Heading { title, .. } = &r.kind {
            assert!(
                text.contains(title.as_str()) && !text.ends_with('\r'),
                "{text:?}"
            );
        }
        if let RecordKind::Link { text: t, .. } = &r.kind {
            assert!(text.starts_with(&format!("[{t}](")));
        }
    }
}

// traceability: untraced - roadmap KG-02-R1 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r1_duplicate_headings_get_stable_distinct_anchors() {
    let d = doc(
        "docs/a.md",
        1,
        "# Intro\n## Intro\n# Intro!\n# ¿Qué tal? Hello_World 2\n#\n# \n# !!! ##\n",
    );
    let anchors: Vec<&str> = d
        .headings()
        .iter()
        .map(|r| match &r.kind {
            RecordKind::Heading { anchor, .. } => anchor.as_str(),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(
        anchors,
        vec![
            "intro",
            "intro-1",
            "intro-2",
            "qué-tal-hello_world-2",
            "section",
            "section-1"
        ]
    );
}

// traceability: untraced - roadmap KG-02-R1 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r1_record_budget_and_value_bounds_report_partial_coverage() {
    let text = "# A\n# B\n# C\n# D\n";
    let d = compile(
        &SourceRevision {
            path: "docs/a.md",
            revision: 1,
            scope: "docs",
            bytes: text.as_bytes(),
        },
        &KgLimits {
            max_records: 3,
            ..KgLimits::default()
        },
    );
    assert_eq!(d.records.len(), 3);
    assert_eq!(
        d.coverage,
        Coverage::Partial(vec![CoverageIssue::RecordBudget { max: 3 }])
    );

    let long = format!("---\nok: yes\nbig: {}\n---\n# T\n", "x".repeat(40));
    let d = compile(
        &SourceRevision {
            path: "docs/a.md",
            revision: 1,
            scope: "docs",
            bytes: long.as_bytes(),
        },
        &KgLimits {
            max_value_bytes: 16,
            ..KgLimits::default()
        },
    );
    assert_eq!(
        d.coverage,
        Coverage::Partial(vec![CoverageIssue::ValueTooLong { line: 2 }])
    );
    assert!(d.records.iter().any(|r| r.kind
        == RecordKind::Property {
            key: "ok".into(),
            value: "yes".into()
        }));
    assert!(!d
        .records
        .iter()
        .any(|r| matches!(&r.kind, RecordKind::Property { key, .. } if key == "big")));
}

// traceability: untraced - roadmap KG-02-R1 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r1_local_links_resolve_relative_to_the_source_and_never_escape() {
    let d = doc(
        "docs/sub/a.md",
        1,
        "[b](b.md) [c](./c/d.md#x) [up](../top.md?q=1) [esc](../../../out.md) [m](mailto:x@y.z) [abs](/etc/passwd) [js](javascript:alert(1)) [data](data:text/html,x)\n",
    );
    assert_eq!(
        link_targets(&d),
        vec![
            format!("{:?}", local(Some("docs/sub/b.md"), None)),
            format!("{:?}", local(Some("docs/sub/c/d.md"), Some("x"))),
            format!("{:?}", local(Some("docs/top.md"), None)),
            format!("{:?}", local(None, None)),
            format!("{:?}", LinkTarget::Mailto("mailto:x@y.z".into())),
            format!("{:?}", local(None, None)),
        ]
    );
    let line = "[b](b.md) [c](./c/d.md#x) [up](../top.md?q=1) [esc](../../../out.md) [m](mailto:x@y.z) [abs](/etc/passwd) ";
    assert_eq!(
        d.coverage,
        Coverage::Partial(vec![
            CoverageIssue::DisallowedLink { start: line.len() },
            CoverageIssue::DisallowedLink {
                start: line.len() + "[js](javascript:alert(1)) ".len()
            },
        ]),
        "dangerous schemes are reported, never recorded"
    );
}

// --- R2 ------------------------------------------------------------------------------------

fn ids(v: &[&SourceRecord]) -> Vec<String> {
    v.iter().map(|r| r.id.clone()).collect()
}

// traceability: untraced - roadmap KG-02-R2 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r2_superseded_revisions_retract_obsolete_assertions_and_publish_a_consistent_replacement() {
    let mut g = GraphStore::new();
    let Applied::Replaced(first) = g.submit(doc("docs/a.md", 1, "# Keep\n[b](b.md)\n")) else {
        panic!("first")
    };
    assert!(first.retracted.is_empty());
    assert_eq!(first.asserted.len(), 3);
    let Applied::Replaced(delta) = g.submit(doc("docs/a.md", 2, "# Keep\n[c](c.md)\n")) else {
        panic!("second")
    };
    let all = g.records(&["docs"]);
    assert!(
        all.iter().all(|r| r.revision == 2),
        "no record of revision 1 survives"
    );
    assert_eq!(delta.retracted.len(), 1, "{delta:?}");
    assert_eq!(delta.asserted.len(), 1, "{delta:?}");
    assert!(
        delta.retracted[0] == delta.asserted[0],
        "the link slot changed target: {delta:?}"
    );
    assert!(
        !delta.asserted.iter().any(|id| id.contains("#h:")),
        "the unchanged heading is not re-asserted"
    );
    assert_eq!(
        g.edges(&["docs"]),
        Vec::<(String, String)>::new(),
        "targets that are not known documents create no edge"
    );
    g.submit(doc("docs/c.md", 1, "# C\n"));
    assert_eq!(
        g.edges(&["docs"]),
        vec![("docs/a.md".to_owned(), "docs/c.md".to_owned())]
    );
    let Applied::Replaced(same) = g.submit(doc("docs/a.md", 3, "# Keep\n[c](c.md)\n")) else {
        panic!("third")
    };
    assert_eq!(
        same,
        crate::kg_records::Delta::default(),
        "an identical revision changes nothing"
    );
    assert!(g
        .records(&["docs"])
        .iter()
        .filter(|r| r.path == "docs/a.md")
        .all(|r| r.revision == 3));
}

// traceability: untraced - roadmap KG-02-R2 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r2_out_of_order_and_post_removal_completions_are_ignored() {
    let mut g = GraphStore::new();
    g.submit(doc("docs/a.md", 3, "# Three\n"));
    let before = ids(&g.records(&["docs"]));
    assert_eq!(
        g.submit(doc("docs/a.md", 2, "# Two\n")),
        Applied::Ignored(Stale::OlderOrEqualRevision)
    );
    assert_eq!(
        g.submit(doc("docs/a.md", 3, "# Other three\n")),
        Applied::Ignored(Stale::OlderOrEqualRevision)
    );
    assert_eq!(ids(&g.records(&["docs"])), before);

    let Applied::Replaced(gone) = g.remove("docs/a.md", 4) else {
        panic!("remove")
    };
    assert_eq!(gone.retracted.len(), 2);
    assert!(g.records(&["docs"]).is_empty() && g.document("docs/a.md").is_none());
    assert_eq!(
        g.submit(doc("docs/a.md", 4, "# Late\n")),
        Applied::Ignored(Stale::Removed)
    );
    assert_eq!(g.remove("docs/a.md", 3), Applied::Ignored(Stale::Removed));
    assert!(
        matches!(
            g.submit(doc("docs/a.md", 5, "# Back\n")),
            Applied::Replaced(_)
        ),
        "a newer revision recreates it"
    );
    assert_eq!(
        g.remove("docs/zzz.md", 1),
        Applied::Replaced(crate::kg_records::Delta::default())
    );
    assert_eq!(
        g.submit(doc("docs/zzz.md", 1, "# Late\n")),
        Applied::Ignored(Stale::Removed),
        "a removal of an unknown path still fences late results"
    );
}

// traceability: untraced - roadmap KG-02-R2 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r2_scope_filters_records_and_edges_without_revealing_hidden_documents() {
    let mut g = GraphStore::new();
    g.submit(scoped(
        "docs/a.md",
        1,
        "docs",
        "[s](../secret/s.md) [b](b.md)\n",
    ));
    g.submit(scoped("docs/b.md", 1, "docs", "# B\n"));
    g.submit(scoped(
        "secret/s.md",
        1,
        "secret",
        "# S\n[a](../docs/a.md)\n",
    ));
    assert!(g.records(&["docs"]).iter().all(|r| r.scope == "docs"));
    assert_eq!(
        g.edges(&["docs"]),
        vec![("docs/a.md".to_owned(), "docs/b.md".to_owned())]
    );
    let mut both = g.edges(&["docs", "secret"]);
    both.sort();
    assert_eq!(
        both,
        vec![
            ("docs/a.md".to_owned(), "docs/b.md".to_owned()),
            ("docs/a.md".to_owned(), "secret/s.md".to_owned()),
            ("secret/s.md".to_owned(), "docs/a.md".to_owned()),
        ]
    );
    assert!(g.records(&[]).is_empty() && g.edges(&[]).is_empty());
}

// traceability: untraced - roadmap KG-02 acceptance scenario (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_acceptance_only_the_latest_real_links_appear_and_examples_create_no_edge() {
    let mut g = GraphStore::new();
    g.submit(doc("docs/b.md", 1, "# B\n"));
    g.submit(doc("docs/c.md", 1, "# C\n"));
    let v1 = "# A\n[b](b.md)\n\n```\n[c](c.md)\n```\n";
    let v2 = "# A\n[c](c.md)\n";
    let v3 = "# A\nNow [b](b.md) again.\n\n~~~md\nexample: [c](c.md)\n~~~\n";
    let (r1, r2, r3) = (
        doc("docs/a.md", 1, v1),
        doc("docs/a.md", 2, v2),
        doc("docs/a.md", 3, v3),
    );
    g.submit(r1);
    g.submit(r3);
    assert_eq!(
        g.submit(r2),
        Applied::Ignored(Stale::OlderOrEqualRevision),
        "the old result arrives last"
    );
    assert_eq!(
        g.edges(&["docs"]),
        vec![("docs/a.md".to_owned(), "docs/b.md".to_owned())]
    );
    let links = g
        .records(&["docs"])
        .into_iter()
        .filter(|r| matches!(r.kind, RecordKind::Link { .. }))
        .count();
    assert_eq!(links, 1);
}

// --- R3 ------------------------------------------------------------------------------------

// traceability: untraced - roadmap KG-02-R3 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r3_malformed_or_oversized_files_are_isolated_and_their_bytes_preserved() {
    let bad: Vec<u8> = b"# ok\n\xff\xfe broken\n".to_vec();
    let keep = bad.clone();
    let d = compile(
        &SourceRevision {
            path: "docs/bad.md",
            revision: 1,
            scope: "docs",
            bytes: &bad,
        },
        &KgLimits::default(),
    );
    assert_eq!(bad, keep, "input bytes are never rewritten");
    assert_eq!(
        d.coverage,
        Coverage::Failed(CoverageIssue::InvalidUtf8 { offset: 5 })
    );
    assert!(d.records.is_empty());
    assert_eq!(d.original_len, bad.len());

    let big = "# x\n".repeat(100);
    let d = compile(
        &SourceRevision {
            path: "docs/big.md",
            revision: 1,
            scope: "docs",
            bytes: big.as_bytes(),
        },
        &KgLimits {
            max_bytes: 64,
            ..KgLimits::default()
        },
    );
    assert_eq!(
        d.coverage,
        Coverage::Failed(CoverageIssue::TooLarge { len: 400, max: 64 })
    );
    assert!(d.records.is_empty());

    let unclosed = doc("docs/u.md", 1, "---\ntitle: x\n# Still a heading\n");
    assert_eq!(
        unclosed.coverage,
        Coverage::Partial(vec![CoverageIssue::UnclosedFrontMatter])
    );
    assert_eq!(
        unclosed.headings().len(),
        1,
        "the body is compiled without the broken metadata"
    );

    let malformed = doc(
        "docs/m.md",
        1,
        "---\ngood: 1\nthis line has no separator\n  nested: ignored\n# comment\n---\n# H\n",
    );
    assert_eq!(
        malformed.coverage,
        Coverage::Partial(vec![CoverageIssue::MalformedFrontMatterLine { line: 2 }])
    );
    let props: Vec<_> = malformed
        .records
        .iter()
        .filter(|r| matches!(r.kind, RecordKind::Property { .. }))
        .collect();
    assert_eq!(props.len(), 1);

    let mut g = GraphStore::new();
    g.submit(doc("docs/a.md", 1, "# A\n[b](b.md)\n"));
    g.submit(doc("docs/b.md", 1, "# B\n"));
    g.submit(compile(
        &SourceRevision {
            path: "docs/b.md",
            revision: 2,
            scope: "docs",
            bytes: &bad,
        },
        &KgLimits::default(),
    ));
    assert!(
        g.records(&["docs"]).iter().any(|r| r.path == "docs/a.md"),
        "one malformed file does not disturb others"
    );
    assert_eq!(
        g.document("docs/b.md").map(|d| d.coverage.clone()),
        Some(Coverage::Failed(CoverageIssue::InvalidUtf8 { offset: 5 }))
    );
    assert_eq!(
        g.edges(&["docs"]),
        vec![("docs/a.md".to_owned(), "docs/b.md".to_owned())],
        "the failed document still exists as a target"
    );
}

// traceability: untraced - roadmap KG-02-R3 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r3_embedded_directives_are_never_executed_or_followed() {
    let text = "---\nexec: rm -rf /\ninclude: secret.md\n---\n<!-- include: secret.md -->\n{{< include \"secret.md\" >}}\n<script>fetch('secret.md')</script>\n!include secret.md\n@import \"secret.md\";\n# Title\n";
    let d = doc("docs/a.md", 1, text);
    assert!(
        link_targets(&d).is_empty(),
        "no directive becomes a link: {:?}",
        link_targets(&d)
    );
    assert!(
        d.records.iter().any(|r| r.kind
            == RecordKind::Property {
                key: "exec".into(),
                value: "rm -rf /".into()
            }),
        "values stay literal text"
    );
    let mut g = GraphStore::new();
    g.submit(d);
    g.submit(doc("docs/secret.md", 1, "# Secret\n"));
    assert!(
        g.edges(&["docs"]).is_empty(),
        "directives never create edges"
    );
    assert_eq!(g.document("docs/a.md").expect("doc").headings().len(), 1);
}

// --- Verification: cold vs incremental ----------------------------------------------------

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a>(&mut self, v: &'a [&'a str]) -> &'a str {
        v[usize::try_from(self.next() % v.len() as u64).expect("index")]
    }
}

// traceability: untraced - roadmap KG-02 verification (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_cold_and_incremental_output_agree_across_encodings_and_edits() {
    let blocks: &[&str] = &[
        "# Intro\n",
        "# Intro\n",
        "## Détails ünïcode\n",
        "[b](b.md) and [c](c.md#x)\n",
        "```\n[fake](b.md)\n```\n",
        "Para with `[code](c.md)`\n",
        "---\ntitle: T\n---\n",
        "---\nbroken\n---\n",
        "\n",
        "Setext\n===\n",
    ];
    let paths = ["docs/a.md", "docs/b.md", "docs/c.md"];
    for seed in [1_u64, 42, 0xC0FF_EE00] {
        let mut rng = Rng(seed);
        let mut history: Vec<CompiledDocument> = Vec::new();
        let mut latest: std::collections::BTreeMap<&str, (u64, Vec<u8>)> =
            std::collections::BTreeMap::new();
        for rev in 1..=40_u64 {
            let path = rng.pick(&paths);
            let n = 1 + rng.next() % 6;
            let mut text: String = (0..n).map(|_| rng.pick(blocks)).collect();
            if rng.next() % 4 == 0 {
                text = text.replace('\n', "\r\n");
            }
            let mut bytes = text.into_bytes();
            if rng.next() % 5 == 0 {
                bytes.splice(0..0, [0xEF, 0xBB, 0xBF]);
            }
            if rng.next() % 9 == 0 {
                bytes = format!("# big\n{}", "x ".repeat(3000)).into_bytes();
            }
            let limits = KgLimits {
                max_bytes: 4096,
                ..KgLimits::default()
            };
            history.push(compile(
                &SourceRevision {
                    path,
                    revision: rev,
                    scope: "docs",
                    bytes: &bytes,
                },
                &limits,
            ));
            latest.insert(path, (rev, bytes));
        }
        // incremental: every result, delivered in a shuffled order
        let mut order: Vec<usize> = (0..history.len()).collect();
        for i in (1..order.len()).rev() {
            let j = usize::try_from(rng.next() % (i as u64 + 1)).expect("index");
            order.swap(i, j);
        }
        let mut inc = GraphStore::new();
        for i in order {
            inc.submit(history[i].clone());
        }
        // cold: only the final revision of each path
        let mut cold = GraphStore::new();
        for (path, (rev, bytes)) in &latest {
            cold.submit(compile(
                &SourceRevision {
                    path,
                    revision: *rev,
                    scope: "docs",
                    bytes,
                },
                &KgLimits {
                    max_bytes: 4096,
                    ..KgLimits::default()
                },
            ));
        }
        for p in paths {
            assert_eq!(
                inc.document(p).map(shape),
                cold.document(p).map(shape),
                "seed {seed} {p}"
            );
        }
        assert_eq!(inc.edges(&["docs"]), cold.edges(&["docs"]), "seed {seed}");
    }
}

// traceability: untraced - roadmap KG-02-R1 (#1420) has no F- contract in spec v3.0
#[test]
fn kg02_r1_images_nested_code_spans_and_closing_hashes_are_handled() {
    let text =
        "# Title ##\n# C#\n# - Dashed -\n![img](b.md) [real](c.md)\n`` a ` [x](d.md) `` after\n";
    let d = doc("docs/a.md", 1, text);
    let heads: Vec<(&str, &str)> = d
        .headings()
        .iter()
        .map(|r| match &r.kind {
            RecordKind::Heading { title, anchor, .. } => (title.as_str(), anchor.as_str()),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(
        heads,
        vec![("Title", "title"), ("C#", "c"), ("- Dashed -", "dashed")]
    );
    assert_eq!(
        link_targets(&d),
        vec![format!("{:?}", local(Some("docs/c.md"), None))],
        "images and links inside a double-backtick code span are not links"
    );

    let mut bom_bad = vec![0xEF, 0xBB, 0xBF];
    bom_bad.extend_from_slice(b"ok\n\xff");
    let d = compile(
        &SourceRevision {
            path: "docs/b.md",
            revision: 1,
            scope: "docs",
            bytes: &bom_bad,
        },
        &KgLimits::default(),
    );
    assert_eq!(
        d.coverage,
        Coverage::Failed(CoverageIssue::InvalidUtf8 { offset: 6 }),
        "offset counts the BOM"
    );

    let d = doc(
        "docs/q.md",
        1,
        "---\ntitle: \"Quoted\"\nalt: 'single'\n---\n",
    );
    assert!(d.records.iter().any(|r| r.kind
        == RecordKind::Property {
            key: "title".into(),
            value: "Quoted".into()
        }));
    assert!(d.records.iter().any(|r| r.kind
        == RecordKind::Property {
            key: "alt".into(),
            value: "single".into()
        }));
}
