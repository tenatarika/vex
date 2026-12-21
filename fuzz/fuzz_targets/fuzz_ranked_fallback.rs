#![no_main]

//! Check that ranked fallback is independent of file order in valid indexes.

use libfuzzer_sys::fuzz_target;
use vex::index::symbols::{ParsedFile, ParsedSymbol, SymbolKind};
use vex::search::rerank::RerankContext;
use vex::search::structural::{search_ranked, RERANK_POOL};
use vex::store::{reader::IndexReader, writer::write_index};

fuzz_target!(|data: &[u8]| {
    let Some((&pool_selector, choices)) = data.split_first() else {
        return;
    };
    let pool =
        [1, 2, RERANK_POOL - 1, RERANK_POOL, RERANK_POOL + 1][usize::from(pool_selector) % 5];
    let mut files: Vec<_> = (0..RERANK_POOL + 16)
        .map(|i| {
            let choice = choices.get(i).copied().unwrap_or_default();
            let directory = if choice & 1 == 0 { "tests" } else { "src" };
            let name = match (choice >> 1) & 7 {
                0..=4 => "fetch_alpha_fn",
                5 => "fetch_alpha_gn",
                6 => "fetch_beta_fn",
                _ => "fetch_alpha_in",
            };
            ParsedFile {
                path: format!("{directory}/file_{i:03}.rs"),
                symbols: vec![ParsedSymbol {
                    name: name.to_owned(),
                    kind: SymbolKind::Function,
                    line: 1,
                    signature: None,
                    doc: None,
                    body_tokens: None,
                }],
                refs: Vec::new(),
                call_edges: Vec::new(),
                bound_refs: Vec::new(),
                skeletons: Vec::new(),
                cpp_includes: Vec::new(),
                trigram_bloom: None,
                hierarchy_captures: Vec::new(),
            }
        })
        .collect();
    let tmp = tempfile::tempdir().unwrap();
    let forward_path = tmp.path().join("forward.vex");
    let reversed_path = tmp.path().join("reversed.vex");
    write_index(&files, &forward_path).unwrap();
    files.reverse();
    write_index(&files, &reversed_path).unwrap();
    let forward = IndexReader::open(&forward_path).unwrap();
    let reversed = IndexReader::open(&reversed_path).unwrap();
    let ctx = RerankContext::default();
    for query in ["fetch_", "fetch_alpha_hn"] {
        let rank = |reader: &IndexReader| {
            search_ranked(reader, query, pool, &ctx)
                .into_iter()
                .map(|result| (result.name, result.path))
                .collect::<Vec<_>>()
        };
        assert_eq!(rank(&forward), rank(&reversed));
    }
});
