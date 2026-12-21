//! Blob-SHA addressed parse cache (Phase 14.7).
//!
//! Each entry stores a serialized [`ParsedFile`] keyed by git blob SHA,
//! sharded by the first two hex characters:
//!
//! ```text
//! <root>/blobs/<sha[0..2]>/<sha>.bin
//! ```
//!
//! ## On-disk format
//!
//! ```text
//! offset  size  field
//!      0     4  magic = b"VXBC"
//!      4     2  CACHE_FORMAT_VERSION: u16 (little-endian)
//!      6     4  grammar_fingerprint: u32 (little-endian)
//!     10     1  trigram_bloom_present: u8 (1 = slot holds a real bloom)
//!     11   256  trigram_bloom slot (BLOOM_SLOT bytes; grep skip-index)
//!    267     *  bincode-1.3 payload of ParsedFile
//! ```
//!
//! The trigram bloom (v1.24+, STORAGE-RESEARCH §2) is a pure function of
//! file content, so it's content-addressed and cross-project-shareable
//! exactly like the parse itself — hence it rides in the cache entry
//! rather than being rebuilt on every hit. It sits in a fixed-width slot
//! ahead of the variable-length bincode payload (not inside it: `serde`
//! has no built-in impl for `[u8; 256]`, and a fixed slot keeps the
//! payload offset constant). The `present` flag distinguishes a genuine
//! all-zero bloom (a <3-byte / empty file — skipping it at grep time is
//! correct) from "no bloom recorded" (→ `trigram_bloom = None` → the
//! sidecar writer omits the file → grep full-reads it). Confusing the two
//! would turn a missing bloom into a silent skip — a false negative.
//!
//! ## Invalidation
//!
//! Lookup rejects entries whose `CACHE_FORMAT_VERSION` or `grammar_fingerprint`
//! do not match the current values. Stale entries are overwritten lazily on the
//! next `insert` for the same SHA; `evict_to_cap` cleans up excess entries.
//!
//! ## Concurrency
//!
//! No file locking is used. The cache is content-addressed: concurrent writes
//! of the same SHA produce identical bytes, so last-writer-wins is safe.
//! `insert` writes to a per-PID temporary file and renames atomically.
//!
pub mod git_blobs;

use std::fs;
use std::path::PathBuf;

use anyhow::Context as _;

use crate::index::symbols::ParsedFile;
use crate::parse::language::Language;
use crate::store::pattern_skeletons::grammar_fingerprint_for_lang;

/// Magic bytes at the start of every cache file.
pub const MAGIC: &[u8; 4] = b"VXBC";

/// Bump this whenever `ParsedFile` (or any type it embeds) changes shape.
/// Stale entries with a different version are silently ignored.
///
/// History:
/// - `1`: initial v1.13.0 layout.
/// - `2`: v1.14.1 — covers v1.14.0's `ParsedFile.cpp_includes: Vec<String>`
///   addition (a structurally-incompatible shape change shipped without
///   a bump in v1.14.0 — this version closes the gap retroactively).
/// - `3`: v1.17+ Phase 14.10 — dropped `#[serde(skip)]` from
///   `ParsedSymbol.body_tokens` so the rename-chains builder has the
///   body-token strings on cache hit. Old v2 caches at this position
///   stored a shorter payload (body_tokens skipped) — bincode reads
///   them as truncated. Treating v2 caches as misses on read forces a
///   one-time re-parse, after which v3 entries take over.
/// - `4`: v1.24+ grep trigram skip-index — inserted the
///   `present` flag + `BLOOM_SLOT`-byte trigram bloom between the
///   header and the bincode payload. v3 entries have no slot; treating
///   them as misses forces a one-time re-parse that rebuilds the bloom
///   from bytes, after which v4 entries carry it for free on every hit.
/// - `5`: hierarchy-edges P2 (`docs/HIERARCHY-EDGES.md` §8/§4) — added
///   `ParsedFile.hierarchy_captures: Vec<HierarchyCapture>`, a normal
///   (non-`#[serde(skip)]`) field, so it's part of the bincode payload
///   itself. v4 entries decode to a shorter payload — bincode would either
///   error or, worse, silently misinterpret trailing bytes as unrelated
///   fields on a struct-shape change like this. Treating v4 as a miss
///   forces a one-time re-parse, after which v5 entries carry
///   `hierarchy_captures` for free on every hit.
/// - `6`: same shape, different content — `ParsedSymbol.doc` is now derived
///   per language (attributes and preprocessor lines no longer leak in, docs
///   above annotations are kept).
/// - `7`: persist `ParsedSymbol.doc` so cache hits preserve documentation
///   for embedding and BM25 context. Old entries lack the field.
///
/// The private `index.parse-revision` marker versions index carry behavior,
/// not this serialized payload. Revisions that only change carry semantics
/// reuse valid cache entries and do not bump this value.
pub const CACHE_FORMAT_VERSION: u16 = 7;

fn cache_fingerprint_for_lang(lang: Language) -> u32 {
    let grammar_fingerprint = grammar_fingerprint_for_lang(lang);
    if lang != Language::Dart {
        return grammar_fingerprint;
    }
    let mut input = [0; 6];
    input[..4].copy_from_slice(&grammar_fingerprint.to_le_bytes());
    input[4..].copy_from_slice(&crate::index::parse_revision::DART.to_le_bytes());
    xxhash_rust::xxh3::xxh3_64(&input) as u32
}

/// On-disk header size: 4 (magic) + 2 (version) + 4 (fingerprint).
const HEADER_SIZE: usize = 10;

/// Width of the trigram-bloom slot that follows the 1-byte `present`
/// flag. A local format constant (like `HEADER_SIZE`) so the on-disk
/// format is self-describing; the compile-time assert pins it to the
/// bloom's real size so a P4 bloom-width tune can't silently desync the
/// two (it would fail the build here instead).
const BLOOM_SLOT: usize = 256;
const _: () = assert!(BLOOM_SLOT == crate::grep::trigram::BLOOM_BYTES);

/// Offset of the bincode payload: header + `present` flag + bloom slot.
const PAYLOAD_OFFSET: usize = HEADER_SIZE + 1 + BLOOM_SLOT;

/// Step 7-opt — encode `(header || bincode(pf))` for `lang` into a single
/// buffer. Splitting this out of [`BlobCache::insert`] lets the parse pipeline
/// run the CPU-bound serialize on its parallel parse workers while a single
/// background drain thread does only the filesystem writes.
///
/// `pub(crate)` because only the pipeline needs it; the public `insert` API
/// continues to be the canonical "serialize + write" entry point for tests
/// and any future callers.
pub(crate) fn encode_entry(lang: Language, pf: &ParsedFile) -> bincode::Result<Vec<u8>> {
    encode_entry_with_dart_metadata(lang, pf, None)
}

pub(crate) fn encode_entry_with_dart_metadata(
    lang: Language,
    pf: &ParsedFile,
    metadata: Option<&crate::index::dart_records::DartRecord>,
) -> bincode::Result<Vec<u8>> {
    let payload = if lang == Language::Dart {
        bincode::serialize(&(pf, metadata))?
    } else {
        bincode::serialize(pf)?
    };
    let fingerprint = cache_fingerprint_for_lang(lang);
    let mut buf = Vec::with_capacity(PAYLOAD_OFFSET + payload.len());
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&CACHE_FORMAT_VERSION.to_le_bytes());
    buf.extend_from_slice(&fingerprint.to_le_bytes());
    // Trigram bloom slot. `present = 0` (with a zeroed slot) when the
    // caller never attached a bloom — the reader then yields
    // `trigram_bloom = None` so a missing bloom degrades to a full read,
    // never a silent skip. `parse_files` always sets the bloom on the
    // read path, so freshly-written entries carry `present = 1`.
    match &pf.trigram_bloom {
        Some(bloom) => {
            buf.push(1);
            buf.extend_from_slice(bloom);
        }
        None => {
            buf.push(0);
            buf.extend_from_slice(&[0u8; BLOOM_SLOT]);
        }
    }
    buf.extend_from_slice(&payload);
    Ok(buf)
}

/// Content-addressed on-disk parse cache.
///
/// Construct with an explicit root path; there is no process-global state.
/// Each test can use its own [`tempfile::TempDir`] root without coordination.
pub struct BlobCache {
    root: PathBuf,
}

impl BlobCache {
    /// Create a cache instance rooted at `root`. The directory need not exist
    /// yet; it is created lazily by [`insert`].
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Look up `sha` for `lang`. Returns `None` on any miss or validation
    /// failure (missing file, bad magic, wrong version, wrong fingerprint,
    /// decode error). Never deletes or modifies files.
    pub fn lookup(&self, sha: &str, lang: Language) -> Option<ParsedFile> {
        self.lookup_with_dart_metadata(sha, lang)
            .map(|(parsed, _)| parsed)
    }

    pub(crate) fn lookup_with_dart_metadata(
        &self,
        sha: &str,
        lang: Language,
    ) -> Option<(ParsedFile, Option<crate::index::dart_records::DartRecord>)> {
        let path = self.entry_path(sha);
        let data = fs::read(&path).ok()?;

        if data.len() < PAYLOAD_OFFSET {
            return None;
        }

        // Validate magic.
        if &data[0..4] != MAGIC {
            return None;
        }

        // Validate version.
        let version = u16::from_le_bytes([data[4], data[5]]);
        if version != CACHE_FORMAT_VERSION {
            return None;
        }

        // Validate grammar fingerprint.
        let stored_fp = u32::from_le_bytes([data[6], data[7], data[8], data[9]]);
        let expected_fp = cache_fingerprint_for_lang(lang);
        if stored_fp != expected_fp {
            return None;
        }

        // Trigram bloom slot: `present` flag at HEADER_SIZE, then
        // BLOOM_SLOT bytes. `present == 0` → `None` (no bloom recorded;
        // the file will be full-read at grep time). Any other flag byte
        // is treated as present (defensive: only 0/1 are ever written).
        let present = data[HEADER_SIZE];
        let trigram_bloom = if present == 0 {
            None
        } else {
            let slot = &data[HEADER_SIZE + 1..HEADER_SIZE + 1 + BLOOM_SLOT];
            let mut bloom = [0u8; BLOOM_SLOT];
            bloom.copy_from_slice(slot);
            Some(bloom)
        };

        // Decode payload and re-attach the transient (serde-skipped) bloom.
        let (mut pf, metadata) = if lang == Language::Dart {
            let (parsed, metadata): (ParsedFile, Option<crate::index::dart_records::DartRecord>) =
                bincode::deserialize(&data[PAYLOAD_OFFSET..]).ok()?;
            (parsed, metadata)
        } else {
            (
                bincode::deserialize::<ParsedFile>(&data[PAYLOAD_OFFSET..]).ok()?,
                None,
            )
        };
        pf.trigram_bloom = trigram_bloom;
        Some((pf, metadata))
    }

    /// Serialize `pf` and write it to the cache entry for `sha` / `lang`.
    ///
    /// Uses an atomic rename (write to `<sha>.bin.tmp.<pid>`, then rename onto
    /// `<sha>.bin`) so concurrent writers do not observe partial files.
    ///
    /// The production pipeline does not call this directly — it uses
    /// [`encode_entry`] on parse workers + [`Self::write_entry_bytes`] on a
    /// single drain thread so serialize stays parallel and only the syscalls
    /// serialize. `insert` remains the canonical "serialize + write" entry
    /// point for tests and any future direct-write callers.
    #[allow(dead_code)]
    pub fn insert(&self, sha: &str, lang: Language, pf: &ParsedFile) -> anyhow::Result<()> {
        let buf = encode_entry(lang, pf)
            .with_context(|| format!("failed to serialize ParsedFile for sha {sha}"))?;
        self.write_entry_bytes(sha, &buf)
    }

    /// Phase 14.7 Step 7-opt — write a fully-encoded entry blob (header +
    /// bincode payload) for `sha`. The blob MUST have been produced by
    /// [`encode_entry`] so the magic / version / grammar fingerprint header
    /// is correct. This is the "I/O only" half of [`insert`], split out so
    /// the parse pipeline can serialize on the parse worker (parallelized
    /// CPU work) and only forward the bytes to a single drain thread that
    /// does the two filesystem syscalls. Public API of [`insert`] is
    /// unchanged.
    pub(crate) fn write_entry_bytes(&self, sha: &str, buf: &[u8]) -> anyhow::Result<()> {
        let entry_path = self.entry_path(sha);
        let shard_dir = entry_path
            .parent()
            .expect("entry path always has a parent shard directory");

        fs::create_dir_all(shard_dir).with_context(|| {
            format!("failed to create cache shard dir: {}", shard_dir.display())
        })?;

        // Write to a temp file, then atomically rename onto the final path.
        let tmp_path = shard_dir.join(format!("{sha}.bin.tmp.{}", std::process::id()));
        fs::write(&tmp_path, buf)
            .with_context(|| format!("failed to write temp cache file: {}", tmp_path.display()))?;

        fs::rename(&tmp_path, &entry_path).with_context(|| {
            format!(
                "failed to rename {} → {}",
                tmp_path.display(),
                entry_path.display()
            )
        })?;

        Ok(())
    }

    /// Evict the oldest cache entries (by mtime) until the total size of all
    /// entries in the blobs directory is ≤ `cap_bytes`. If the total is already
    /// within the cap, this is a no-op.
    ///
    /// Per-file errors (e.g. concurrent deletion by another process) are logged
    /// and skipped; the function always returns `Ok(())`.
    pub fn evict_to_cap(&self, cap_bytes: u64) -> anyhow::Result<()> {
        if !self.root.exists() {
            return Ok(());
        }

        // Collect (path, size, mtime) for every .bin file under <root>/<shard>/.
        let mut entries: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();

        let shard_iter = match fs::read_dir(&self.root) {
            Ok(it) => it,
            Err(e) => {
                tracing::warn!("evict_to_cap: failed to read blobs dir: {e}");
                return Ok(());
            }
        };

        for shard_entry in shard_iter {
            let shard_entry = match shard_entry {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!("evict_to_cap: failed to read shard dir entry: {e}");
                    continue;
                }
            };

            let shard_path = shard_entry.path();
            if !shard_path.is_dir() {
                continue;
            }

            let file_iter = match fs::read_dir(&shard_path) {
                Ok(it) => it,
                Err(e) => {
                    tracing::warn!(
                        "evict_to_cap: failed to read shard {}: {e}",
                        shard_path.display()
                    );
                    continue;
                }
            };

            for file_entry in file_iter {
                let file_entry = match file_entry {
                    Ok(e) => e,
                    Err(e) => {
                        tracing::warn!("evict_to_cap: failed to read file entry: {e}");
                        continue;
                    }
                };

                let file_path = file_entry.path();
                let meta = match fs::metadata(&file_path) {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::warn!("evict_to_cap: failed to stat {}: {e}", file_path.display());
                        continue;
                    }
                };

                let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                entries.push((file_path, meta.len(), mtime));
            }
        }

        // Check whether eviction is needed.
        let total: u64 = entries.iter().map(|(_, sz, _)| sz).sum();
        if total <= cap_bytes {
            return Ok(());
        }

        // Sort oldest-first by mtime (ascending).
        entries.sort_by_key(|(_, _, mtime)| *mtime);

        // Delete oldest-first until the total fits the cap. The cap is a soft
        // budget — a single oversized entry that alone exceeds the cap will
        // still be evicted, which is the intent (over-budget caches must
        // shrink, even at the cost of a single re-parse on the next miss).
        let mut remaining = total;
        for (path, size, _) in entries {
            if remaining <= cap_bytes {
                break;
            }
            if let Err(e) = fs::remove_file(&path) {
                tracing::warn!("evict_to_cap: failed to remove {}: {e}", path.display());
                continue;
            }
            remaining = remaining.saturating_sub(size);
        }

        Ok(())
    }

    // ── Private helpers ──────────────────────────────────────────────────────

    /// Build the path `<root>/<sha[0..2]>/<sha>.bin`.
    ///
    /// `root` is the value passed to [`BlobCache::new`]; callers (notably
    /// [`crate::util::config::blob_cache_dir`]) own the directory naming. Avoid
    /// hardcoding extra path segments here so that a configured `<root>` is
    /// the actual root rather than an accidental grandparent.
    fn entry_path(&self, sha: &str) -> PathBuf {
        debug_assert!(
            sha.len() >= 2,
            "blob SHA must be at least 2 chars; got {} for {sha:?}",
            sha.len()
        );
        let shard = &sha[..2.min(sha.len())];
        self.root.join(shard).join(format!("{sha}.bin"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn parsed_file() -> ParsedFile {
        ParsedFile {
            path: "src/lib.rs".into(),
            symbols: Vec::new(),
            refs: Vec::new(),
            call_edges: Vec::new(),
            bound_refs: Vec::new(),
            skeletons: Vec::new(),
            cpp_includes: Vec::new(),
            trigram_bloom: None,
            hierarchy_captures: Vec::new(),
        }
    }

    #[test]
    fn native_cache_payload_is_the_existing_parsed_file_encoding() {
        let parsed = parsed_file();
        let bytes = encode_entry(Language::Rust, &parsed).unwrap();
        assert_eq!(
            &bytes[PAYLOAD_OFFSET..],
            &bincode::serialize(&parsed).unwrap()
        );
    }

    #[test]
    fn dart_cache_round_trips_raw_metadata() {
        let dir = TempDir::new().unwrap();
        let cache = BlobCache::new(dir.path().join("blobs"));
        let sha = "dabcde0123456789abcdef0123456789abcdef01";
        let mut parsed = parsed_file();
        parsed.path = "lib/source.dart".into();
        let metadata = crate::index::dart_records::DartRecord {
            source_fingerprint: 17,
            declarations: vec![crate::index::dart_records::DartDeclaration {
                owner: "Owner".into(),
                member: "member".into(),
                kind: crate::index::dart_records::DartDeclarationKind::StaticMethod,
            }],
            raw_refs: vec![crate::index::symbols::ParsedRef {
                name: "Owner.member".into(),
                line: 8,
                context: Some("Owner.member()".into()),
            }],
            raw_calls: vec![crate::index::symbols::RawCallEdge {
                caller_fn_name: "caller".into(),
                caller_fn_line: 4,
                callee_name: "Owner.member".into(),
                line: 8,
            }],
        };
        let encoded =
            encode_entry_with_dart_metadata(Language::Dart, &parsed, Some(&metadata)).unwrap();
        cache.write_entry_bytes(sha, &encoded).unwrap();
        assert_eq!(
            cache
                .lookup_with_dart_metadata(sha, Language::Dart)
                .unwrap()
                .1
                .unwrap()
                .raw_calls[0]
                .callee_name,
            "Owner.member"
        );
    }

    #[test]
    fn old_dart_fingerprint_misses_and_non_dart_fingerprint_remains_valid() {
        let dir = TempDir::new().unwrap();
        let cache = BlobCache::new(dir.path().join("blobs"));
        let sha = "0123456789abcdef0123456789abcdef01234567";

        let rust_path = cache.entry_path(sha);
        fs::create_dir_all(rust_path.parent().unwrap()).unwrap();
        fs::write(
            &rust_path,
            encode_entry(Language::Rust, &parsed_file()).unwrap(),
        )
        .unwrap();
        let rust_bytes = fs::read(&rust_path).unwrap();
        assert!(cache.lookup(sha, Language::Rust).is_some());

        let dart_sha = "abcdef0123456789abcdef0123456789abcdef01";
        let dart_path = cache.entry_path(dart_sha);
        fs::create_dir_all(dart_path.parent().unwrap()).unwrap();
        let mut old_entry = encode_entry(Language::Dart, &parsed_file()).unwrap();
        old_entry[6..10]
            .copy_from_slice(&grammar_fingerprint_for_lang(Language::Dart).to_le_bytes());
        fs::write(&dart_path, old_entry).unwrap();
        let old_dart_bytes = fs::read(&dart_path).unwrap();
        assert!(cache.lookup(dart_sha, Language::Dart).is_none());
        assert_eq!(fs::read(&rust_path).unwrap(), rust_bytes);
        assert_eq!(fs::read(&dart_path).unwrap(), old_dart_bytes);
    }
}
