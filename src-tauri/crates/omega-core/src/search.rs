//! Project-wide text search (ripgrep's `ignore` walker + `regex`), shared by Omega and omega-agent,
//! so a search in a folder on an SSH server finds the same as a local one.
use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SearchOptions {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// e.g. "*.py,!test*" (empty = all files)
    pub mask: String,
    /// Restrict to these absolute files (scope "open files"); empty = walk `root`.
    pub files: Vec<String>,
    pub max_results: usize,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Hit {
    pub file: String,
    pub line: usize,
    /// UTF-16 column offsets of every match on the line (start, end).
    pub ranges: Vec<(usize, usize)>,
    pub text: String,
    /// Guest searches: the version of the whole line, as `text` can be cut short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

pub const SKIP_DIRS: &[&str] = &["node_modules", "target", "__pycache__", ".venv", "venv", ".git", ".idea", ".gradle", ".mypy_cache", ".pytest_cache", "dist", "build"];

pub fn build_mask(mask: &str) -> Result<(Option<GlobSet>, Option<GlobSet>), String> {
    let (mut inc, mut exc) = (GlobSetBuilder::new(), GlobSetBuilder::new());
    let (mut has_inc, mut has_exc) = (false, false);
    for part in mask.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        let (neg, pat) = part.strip_prefix('!').map(|p| (true, p)).unwrap_or((false, part));
        // Bare names match anywhere: "*.py" → "**/*.py"
        let pat = if pat.contains('/') { pat.to_string() } else { format!("**/{pat}") };
        let g = Glob::new(&pat).map_err(|e| e.to_string())?;
        if neg {
            exc.add(g);
            has_exc = true;
        } else {
            inc.add(g);
            has_inc = true;
        }
    }
    let b = |b: GlobSetBuilder, has: bool| -> Result<Option<GlobSet>, String> { if has { b.build().map(Some).map_err(|e| e.to_string()) } else { Ok(None) } };
    Ok((b(inc, has_inc)?, b(exc, has_exc)?))
}

pub fn utf16_col(line: &str, byte: usize) -> usize {
    line[..byte].encode_utf16().count()
}

pub fn regex_builder(query: &str, case_sensitive: bool, whole_word: bool, is_regex: bool) -> RegexBuilder {
    let pattern = if is_regex { query.to_string() } else { regex::escape(query) };
    let pattern = if whole_word { format!(r"\b(?:{pattern})\b") } else { pattern };
    let mut b = RegexBuilder::new(&pattern);
    b.case_insensitive(!case_sensitive);
    b
}

pub fn build_regex(query: &str, case_sensitive: bool, whole_word: bool, is_regex: bool) -> Result<regex::Regex, regex::Error> {
    regex_builder(query, case_sensitive, whole_word, is_regex).build()
}

/// Matches every line of one file. `total` counts matches across files; returns the hits and
/// whether `max_results` was reached (stops after the line that reached it).
pub fn match_text(re: &regex::Regex, file: &str, text: &str, total: &mut usize, max_results: usize) -> (Vec<Hit>, bool) {
    let mut hits = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let ranges: Vec<(usize, usize)> = re.find_iter(line).filter(|m| m.end() > m.start()).map(|m| (utf16_col(line, m.start()), utf16_col(line, m.end()))).collect();
        if ranges.is_empty() {
            continue;
        }
        *total += ranges.len();
        let shown: String = line.chars().take(400).collect();
        hits.push(Hit { file: file.to_string(), line: n + 1, ranges, text: shown, version: None });
        if *total >= max_results {
            return (hits, true);
        }
    }
    (hits, false)
}

/// Where a guest's walk ends early. `hit` tells the guest that the result is incomplete.
pub struct WalkLimit {
    pub max: usize,
    pub deadline: std::time::Instant,
    pub hit: std::cell::Cell<bool>,
}

impl WalkLimit {
    pub fn reached(&self, found: usize) -> bool {
        let over = found >= self.max || std::time::Instant::now() > self.deadline;
        if over {
            self.hit.set(true);
        }
        over
    }
}

/// The files a search looks at: every non-ignored file under `root` (or `opts.files`), filtered by
/// the mask. `None` if the search was cancelled while walking.
pub fn candidates(root: &str, opts: &SearchOptions, inc: &Option<GlobSet>, exc: &Option<GlobSet>, cancelled: &dyn Fn() -> bool, limit: Option<&WalkLimit>) -> Option<Vec<std::path::PathBuf>> {
    let root_path = std::path::Path::new(root);
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    if opts.files.is_empty() {
        let walker = ignore::WalkBuilder::new(root)
            .hidden(true)
            .git_ignore(true)
            .git_global(true)
            .parents(true)
            .require_git(false)
            .filter_entry(|e| !(e.file_type().is_some_and(|t| t.is_dir()) && SKIP_DIRS.contains(&e.file_name().to_string_lossy().as_ref())))
            .build();
        for entry in walker.flatten() {
            if cancelled() {
                return None;
            }
            if limit.is_some_and(|l| l.reached(paths.len())) {
                break;
            }
            if entry.file_type().is_some_and(|t| t.is_file()) {
                paths.push(entry.into_path());
            }
        }
    } else {
        paths = opts.files.iter().map(std::path::PathBuf::from).collect();
    }
    paths.retain(|path| {
        // Globs use "/" (also on Windows).
        let rel = crate::fs::norm(path.strip_prefix(root_path).unwrap_or(path));
        inc.as_ref().is_none_or(|i| i.is_match(rel.as_str())) && !exc.as_ref().is_some_and(|x| x.is_match(rel.as_str()))
    });
    Some(paths)
}

pub const MAX_TEXT: u64 = 8 * 1024 * 1024;

/// Opens a regular file for reading. Anything else (FIFO, device, folder) is refused without
/// blocking on it, also if the path is swapped for one between the check and the open.
pub fn open_regular(path: &Path) -> Option<(std::fs::File, std::fs::Metadata)> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    meta.is_file().then_some((file, meta))
}

/// At most `MAX_TEXT` bytes of an open file; `None` if it holds more.
pub fn read_bounded(file: &mut std::fs::File, size: u64) -> Option<Vec<u8>> {
    if size > MAX_TEXT {
        return None;
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(MAX_TEXT + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_TEXT).then_some(bytes)
}

/// The file's text, or `None` for unreadable, binary, huge or non-UTF-8 files (never searched).
pub fn read_text(path: &std::path::Path) -> Option<String> {
    let (mut file, meta) = open_regular(path)?;
    let bytes = read_bounded(&mut file, meta.len())?;
    if bytes[..bytes.len().min(8000)].contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Every file in the search scope with at least one match, without a result cap (Replace All
/// when the hit list was truncated).
pub fn matching_files(root: &str, opts: &SearchOptions) -> Result<Vec<String>, String> {
    if opts.query.is_empty() {
        return Ok(Vec::new());
    }
    let re = build_regex(&opts.query, opts.case_sensitive, opts.whole_word, opts.regex).map_err(|e| e.to_string())?;
    let (inc, exc) = build_mask(&opts.mask)?;
    let paths = candidates(root, opts, &inc, &exc, &|| false, None).unwrap_or_default();
    Ok(paths.iter().filter(|p| read_text(p).is_some_and(|t| re.find_iter(&t).any(|m| m.end() > m.start()))).map(|p| crate::fs::norm(p)).collect())
}


/// What a finished search found.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub files: usize,
    pub hits: usize,
    pub truncated: bool,
    pub error: Option<String>,
}

/// Runs a search, handing hits to `emit` in batches (at most every 60 ms or 200 hits). `None` if
/// `cancelled` stopped it.
pub fn search_streaming(root: &str, opts: &SearchOptions, cancelled: &dyn Fn() -> bool, emit: &mut dyn FnMut(Vec<Hit>)) -> Option<Summary> {
    if opts.query.is_empty() {
        return Some(Summary::default());
    }
    let re = match build_regex(&opts.query, opts.case_sensitive, opts.whole_word, opts.regex) {
        Ok(r) => r,
        Err(e) => return Some(Summary { error: Some(e.to_string()), ..Default::default() }),
    };
    let (inc, exc) = match build_mask(&opts.mask) {
        Ok(m) => m,
        Err(e) => return Some(Summary { error: Some(e), ..Default::default() }),
    };
    let paths = candidates(root, opts, &inc, &exc, cancelled, None)?;
    let (mut total, mut files_with_hits, mut truncated) = (0usize, 0usize, false);
    let mut batch: Vec<Hit> = Vec::new();
    let mut last_emit = std::time::Instant::now();
    for path in paths {
        if cancelled() {
            return None;
        }
        let Some(text) = read_text(&path) else { continue };
        let (hits, t) = match_text(&re, &crate::fs::norm(&path), &text, &mut total, opts.max_results);
        if !hits.is_empty() {
            files_with_hits += 1;
        }
        batch.extend(hits);
        truncated = t;
        if batch.len() >= 200 || (last_emit.elapsed().as_millis() > 60 && !batch.is_empty()) {
            emit(std::mem::take(&mut batch));
            last_emit = std::time::Instant::now();
        }
        if truncated {
            break;
        }
    }
    if !batch.is_empty() {
        emit(batch);
    }
    Some(Summary { files: files_with_hits, hits: total, truncated, error: None })
}
