//! Project-wide text search (ripgrep's `ignore` walker + `regex`), streamed to the UI.
//! A new search cancels the previous one. Respects .gitignore and skips dependency/build dirs.
pub use omega_core::search::*;
use omega_core::guest::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::AppHandle;

/// The running search of each window (a new one cancels only that window's previous one).
static CURRENT: std::sync::LazyLock<Mutex<HashMap<String, Arc<AtomicU64>>>> = std::sync::LazyLock::new(Default::default);

fn current(owner: &str) -> Arc<AtomicU64> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).entry(owner.to_string()).or_default().clone()
}

/// Stops the window's search and forgets its slot.
pub fn cancel_window(owner: &str) {
    if let Some(c) = CURRENT.lock().unwrap_or_else(|e| e.into_inner()).remove(owner) {
        c.store(0, Ordering::SeqCst);
    }
}

#[derive(Serialize, Clone)]
pub(crate) struct Batch {
    pub id: u64,
    pub hits: Vec<Hit>,
}

#[derive(Serialize, Clone)]
pub(crate) struct Done {
    pub id: u64,
    pub files: usize,
    pub hits: usize,
    pub truncated: bool,
    pub error: Option<String>,
}

#[tauri::command]
pub fn search_text(app: AppHandle, window: tauri::WebviewWindow, id: u64, root: String, opts: SearchOptions) -> Result<u64, String> {
    let owner = window.label().to_string();
    let slot = current(&owner);
    // The caller picks the id so it can match events that arrive before this call returns.
    slot.store(id, Ordering::SeqCst);
    // A folder on an SSH server is searched by its agent (#314).
    if let Some(r) = crate::remote::of(&root) {
        crate::remote::procs::search_text(app, owner, id, r, opts, slot);
        return Ok(id);
    }
    if opts.query.is_empty() {
        crate::windows::emit(&app, &owner, "search-done", Done { id, files: 0, hits: 0, truncated: false, error: None });
        return Ok(id);
    }
    std::thread::spawn(move || {
        let cancelled = || slot.load(Ordering::SeqCst) != id;
        let mut emit = |hits: Vec<Hit>| crate::windows::emit(&app, &owner, "search-hits", Batch { id, hits });
        let Some(sum) = search_streaming(&root, &opts, &cancelled, &mut emit) else { return };
        crate::windows::emit(&app, &owner, "search-done", Done { id, files: sum.files, hits: sum.hits, truncated: sum.truncated, error: sum.error });
    });
    Ok(id)
}

#[tauri::command]
pub async fn search_files(root: String, opts: SearchOptions) -> Result<Vec<String>, String> {
    if let Some(r) = crate::remote::of(&root) {
        return crate::remote::procs::search_files(r, opts).await;
    }
    tauri::async_runtime::spawn_blocking(move || matching_files(&root, &opts)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn search_cancel(window: tauri::WebviewWindow) {
    current(window.label()).store(0, Ordering::SeqCst);
    crate::remote::procs::cancel_search(window.label());
}

// ------------------------------------------------------------------ Code Together guests
//
// One-shot searches for a guest, run on the host. They don't touch `CURRENT`, so a guest never
// cancels the host's own search, and everything they return is relative to the project.

const GUEST_MAX_EDITS: usize = 200_000;
/// New text per file: it travels to every guest as one update.
const GUEST_MAX_INSERT: usize = 8 * 1024 * 1024;

static GUEST_RUNS: std::sync::LazyLock<Mutex<HashMap<u64, Arc<AtomicBool>>>> = std::sync::LazyLock::new(Default::default);

/// The cancel flag of a guest search; it's removed when the search ends.
struct GuestRun(u64, Arc<AtomicBool>);

impl GuestRun {
    fn new(token: u64) -> Self {
        Self(token, guest_flag(token))
    }
    fn stopped(&self) -> bool {
        self.1.load(Ordering::SeqCst)
    }
}

impl Drop for GuestRun {
    fn drop(&mut self) {
        if let Ok(mut runs) = GUEST_RUNS.lock() {
            runs.remove(&self.0);
        }
    }
}

fn guest_flag(token: u64) -> Arc<AtomicBool> {
    let mut runs = GUEST_RUNS.lock().unwrap_or_else(|e| e.into_inner());
    // A cancel that arrives after its search ended leaves a flag nobody holds.
    if runs.len() > 256 {
        runs.retain(|_, f| Arc::strong_count(f) > 1);
    }
    runs.entry(token).or_default().clone()
}

#[tauri::command]
pub fn guest_search_cancel(app: AppHandle, window: tauri::WebviewWindow, token: u64) {
    if !crate::collab::can_cancel(&app, &window) {
        return;
    }
    crate::remote::guest_cancel(token);
    guest_flag(token).store(true, Ordering::SeqCst);
}











/// Blocking work of a guest's call, on its own thread with its cancel flag.
async fn guest_blocking<T: Send + 'static>(token: u64, f: impl FnOnce(&GuestRun) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || f(&GuestRun::new(token))).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn guest_search_text(app: AppHandle, window: tauri::WebviewWindow, token: u64, root: String, query: GuestQuery) -> Result<GuestHits, String> {
    crate::collab::guard(&app, &window, Some(&root))?;
    if let Some(r) = crate::remote::of(&root) {
        return crate::remote::guest_call(&r, token, omega_core::proto::Op::GuestSearch { token, root: r.path.clone(), query }).await;
    }
    guest_blocking(token, move |run| run_guest_search(&root, &query, &|| run.stopped())).await
}

#[tauri::command]
pub async fn guest_search_matching(app: AppHandle, window: tauri::WebviewWindow, token: u64, root: String, query: GuestQuery) -> Result<GuestFiles, String> {
    crate::collab::guard(&app, &window, Some(&root))?;
    if let Some(r) = crate::remote::of(&root) {
        return crate::remote::guest_call(&r, token, omega_core::proto::Op::GuestMatching { token, root: r.path.clone(), query }).await;
    }
    guest_blocking(token, move |run| run_guest_matching(&root, &query, &|| run.stopped())).await
}


#[tauri::command]
pub async fn guest_list_files(app: AppHandle, window: tauri::WebviewWindow, token: u64, root: String) -> Result<GuestFiles, String> {
    crate::collab::guard(&app, &window, Some(&root))?;
    if let Some(r) = crate::remote::of(&root) {
        return crate::remote::guest_call(&r, token, omega_core::proto::Op::GuestList { token, root: r.path.clone() }).await;
    }
    guest_blocking(token, move |run| run_guest_list(&root, &|| run.stopped())).await
}


#[tauri::command]
pub async fn guest_read_text(app: AppHandle, window: tauri::WebviewWindow, root: String, rel: String) -> Result<Option<String>, String> {
    crate::collab::guard(&app, &window, Some(&root))?;
    if let Some(r) = crate::remote::of(&root) {
        return r.call(omega_core::proto::Op::GuestReadText { root: r.path.clone(), rel }).await;
    }
    tauri::async_runtime::spawn_blocking(move || Ok(read_guest_file(&root, &rel))).await.map_err(|e| e.to_string())?
}



#[tauri::command]
pub async fn guest_write_check(app: AppHandle, window: tauri::WebviewWindow, root: String, rel: String) -> Result<(), String> {
    crate::collab::guard(&app, &window, Some(&root))?;
    if let Some(r) = crate::remote::of(&root) {
        return r.call(omega_core::proto::Op::GuestWriteCheck { root: r.path.clone(), rel }).await;
    }
    tauri::async_runtime::spawn_blocking(move || check_guest_write(&root, &rel)).await.map_err(|e| e.to_string())?
}


#[tauri::command]
pub async fn guest_write_text(app: AppHandle, window: tauri::WebviewWindow, root: String, rel: String, expected: String, content: String) -> Result<(), String> {
    crate::collab::guard(&app, &window, Some(&root))?;
    if let Some(r) = crate::remote::of(&root) {
        return r.call(omega_core::proto::Op::GuestWriteText { root: r.path.clone(), rel, expected, content }).await;
    }
    tauri::async_runtime::spawn_blocking(move || write_guest_file(&root, &rel, &expected, &content)).await.map_err(|e| e.to_string())?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuestReplace {
    query: String,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    replacement: String,
    /// Only this line (1-based), for "Replace" on one hit.
    line: Option<usize>,
    /// The text version the guest saw (Replace All).
    #[serde(default)]
    expect_version: Option<String>,
    /// The version of `line` the guest saw (Replace on one hit).
    #[serde(default)]
    expect_line: Option<String>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct ReplacePlan {
    /// (from, to, text) in UTF-16 offsets of the whole text, in ascending order.
    edits: Vec<(usize, usize, String)>,
    count: usize,
    /// Version of the text this plan is for.
    version: String,
}

/// Whether the text is still what the guest saw. Without an expectation nothing is replaced.
fn check_expected(text: &str, r: &GuestReplace) -> Result<(), String> {
    let same = match (&r.expect_version, r.line, &r.expect_line) {
        (Some(version), _, _) => *version == text_version(text),
        (None, Some(line), Some(expected)) => line >= 1 && text.lines().nth(line - 1).is_some_and(|l| text_version(l) == *expected),
        _ => false,
    };
    if same { Ok(()) } else { Err("changed".into()) }
}

/// Expands a replacement like JS `String.replace` does, the syntax the host's Replace uses:
/// `$$`, `$&`, `` $` ``, `$'`, `$1`..`$99`, `$<name>`. Anything else stays as written.
fn expand_replacement(rep: &str, caps: &regex::Captures, line: &str, has_names: bool, out: &mut String) {
    let whole = caps.get(0).expect("group 0 always exists");
    let b = rep.as_bytes();
    let mut i = 0;
    while let Some(off) = rep[i..].find('$') {
        out.push_str(&rep[i..i + off]);
        i += off;
        let (next, after) = (b.get(i + 1).copied(), b.get(i + 2).copied());
        match next {
            Some(b'$') => (out.push('$'), i += 2).1,
            Some(b'&') => (out.push_str(whole.as_str()), i += 2).1,
            Some(b'`') => (out.push_str(&line[..whole.start()]), i += 2).1,
            Some(b'\'') => (out.push_str(&line[whole.end()..]), i += 2).1,
            Some(b'<') if has_names => match rep[i + 2..].find('>') {
                Some(end) => {
                    if let Some(m) = caps.name(&rep[i + 2..i + 2 + end]) {
                        out.push_str(m.as_str());
                    }
                    i += end + 3;
                }
                None => (out.push('$'), i += 1).1,
            },
            Some(d) if d.is_ascii_digit() => {
                let one = (d - b'0') as usize;
                let two = after.filter(u8::is_ascii_digit).map(|e| one * 10 + (e - b'0') as usize);
                let (group, len) = match two {
                    Some(n) if n >= 1 && n < caps.len() => (n, 3),
                    _ if one >= 1 && one < caps.len() => (one, 2),
                    _ => (0, 0),
                };
                if len == 0 {
                    out.push('$');
                    i += 1;
                } else {
                    out.push_str(caps.get(group).map_or("", |m| m.as_str()));
                    i += len;
                }
            }
            _ => (out.push('$'), i += 1).1,
        }
    }
    out.push_str(&rep[i..]);
}

/// The edits that replace every match, line by line like the search, so Replace changes exactly
/// what the guest saw. A plan of edits (not new text) keeps other people's cursors in place.
fn plan_replace(text: &str, re: &regex::Regex, r: &GuestReplace) -> Result<ReplacePlan, String> {
    let has_names = re.capture_names().flatten().next().is_some();
    let (mut edits, mut inserted, mut offset) = (Vec::new(), 0usize, 0usize);
    for (n, raw) in text.split_inclusive('\n').enumerate() {
        let line = match raw.strip_suffix('\n') {
            Some(l) => l.strip_suffix('\r').unwrap_or(l),
            None => raw,
        };
        if r.line.is_none_or(|only| only == n + 1) {
            for caps in re.captures_iter(line) {
                let m = caps.get(0).expect("group 0 always exists");
                if m.end() == m.start() {
                    continue;
                }
                let mut new = String::new();
                if r.regex {
                    expand_replacement(&r.replacement, &caps, line, has_names, &mut new);
                } else {
                    new.push_str(&r.replacement);
                }
                inserted += new.len();
                if edits.len() >= GUEST_MAX_EDITS || inserted > GUEST_MAX_INSERT {
                    return Err("too_large".into());
                }
                edits.push((offset + utf16_col(line, m.start()), offset + utf16_col(line, m.end()), new));
            }
        }
        offset += raw.encode_utf16().count();
    }
    let count = edits.len();
    Ok(ReplacePlan { edits, count, version: text_version(text) })
}

#[tauri::command]
pub async fn guest_replace_plan(text: String, replace: GuestReplace) -> Result<ReplacePlan, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if text.len() > GUEST_MAX_FILE {
            return Err("too_large".to_string());
        }
        let re = regex_builder(&replace.query, replace.case_sensitive, replace.whole_word, replace.regex).size_limit(GUEST_REGEX_LIMIT).dfa_size_limit(GUEST_REGEX_LIMIT).build().map_err(|_| "bad_pattern".to_string())?;
        check_expected(&text, &replace)?;
        plan_replace(&text, &re, &replace)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn run(query: &str, case_sensitive: bool, whole_word: bool, is_regex: bool, text: &str) -> Vec<Hit> {
        let re = build_regex(query, case_sensitive, whole_word, is_regex).unwrap();
        let mut total = 0;
        match_text(&re, "f", text, &mut total, usize::MAX).0
    }

    fn ranges(hits: &[Hit]) -> Vec<(usize, Vec<(usize, usize)>)> {
        hits.iter().map(|h| (h.line, h.ranges.clone())).collect()
    }

    #[test]
    fn matching_files_has_no_cap_and_respects_the_mask() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big.log"), "line 1\n".repeat(10_000)).unwrap();
        std::fs::write(dir.path().join("late.txt"), "a line\n").unwrap();
        std::fs::write(dir.path().join("skip.md"), "line\n").unwrap();
        std::fs::write(dir.path().join("none.txt"), "nothing\n").unwrap();
        let opts = SearchOptions { query: "line".into(), case_sensitive: false, whole_word: false, regex: false, mask: "!*.md".into(), files: vec![], max_results: 5 };
        let mut files = matching_files(&crate::env::norm(dir.path()), &opts).unwrap();
        files.sort();
        let names: Vec<&str> = files.iter().map(|f| f.rsplit('/').next().unwrap()).collect();
        assert_eq!(names, ["big.log", "late.txt"]);
    }

    fn guest_query(query: &str) -> GuestQuery {
        GuestQuery { query: query.into(), case_sensitive: false, whole_word: false, regex: false, mask: String::new(), folder: String::new(), files: vec![], max_results: 100, overlay: HashMap::new(), omit: HashSet::new() }
    }

    fn guest_project() -> (tempfile::TempDir, tempfile::TempDir, String) {
        let (dir, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let p = dir.path();
        std::fs::create_dir_all(p.join("src")).unwrap();
        std::fs::create_dir_all(p.join(".git")).unwrap();
        std::fs::create_dir_all(p.join("sub/.git")).unwrap();
        std::fs::write(p.join("src/a.txt"), "needle here\n").unwrap();
        std::fs::write(p.join(".git/config"), "needle in git\n").unwrap();
        std::fs::write(p.join("sub/.git/config"), "needle in nested git\n").unwrap();
        std::fs::write(outside.path().join("secret.txt"), "needle outside\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), p.join("ext")).unwrap();
            std::os::unix::fs::symlink(outside.path().join("secret.txt"), p.join("leak.txt")).unwrap();
            std::os::unix::fs::symlink(p.join(".git/config"), p.join("cfg")).unwrap();
            std::os::unix::fs::symlink(p.join("src/a.txt"), p.join("inner.txt")).unwrap();
        }
        let root = crate::env::norm(p.canonicalize().unwrap());
        (dir, outside, root)
    }

    #[test]
    fn guest_search_stays_in_the_project_and_out_of_git() {
        let (_d, _o, root) = guest_project();
        let run = GuestRun::new(9001);
        let r = run_guest_search(&root, &guest_query("needle"), &|| run.stopped()).unwrap();
        let files: Vec<&str> = r.hits.iter().map(|h| h.file.as_str()).collect();
        assert_eq!(files, ["src/a.txt"]);
        assert!(!r.truncated);
    }

    #[cfg(unix)]
    #[test]
    fn guest_open_files_scope_refuses_escapes() {
        let (_d, _o, root) = guest_project();
        let run = GuestRun::new(9002);
        let mut q = guest_query("needle");
        q.files = vec!["leak.txt".into(), "cfg".into(), ".git/config".into(), "ext/secret.txt".into(), "src/a.txt".into()];
        let r = run_guest_search(&root, &q, &|| run.stopped()).unwrap();
        assert_eq!(r.hits.iter().map(|h| h.file.as_str()).collect::<Vec<_>>(), ["src/a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn guest_list_has_no_git_and_no_escaping_links() {
        let (_d, _o, root) = guest_project();
        let run = GuestRun::new(9003);
        let l = run_guest_list(&root, &|| run.stopped()).unwrap();
        assert_eq!(l.files, ["inner.txt", "src/a.txt"]);
        assert!(!l.truncated);
    }

    #[test]
    fn guest_search_reports_truncation_at_the_cap() {
        let (d, _o, root) = guest_project();
        std::fs::write(d.path().join("many.txt"), "needle\n".repeat(50)).unwrap();
        let run = GuestRun::new(9004);
        let mut q = guest_query("needle");
        q.max_results = 10;
        let r = run_guest_search(&root, &q, &|| run.stopped()).unwrap();
        assert!(r.truncated);
        assert!(r.hits.len() <= 10);
    }

    #[test]
    fn guest_search_sees_live_text_of_open_files() {
        let (_d, _o, root) = guest_project();
        let run = GuestRun::new(9005);
        let mut q = guest_query("unsaved");
        q.overlay.insert("src/a.txt".into(), "first\nunsaved text\n".into());
        let r = run_guest_search(&root, &q, &|| run.stopped()).unwrap();
        assert_eq!((r.hits[0].file.as_str(), r.hits[0].line), ("src/a.txt", 2));
    }

    #[test]
    fn guest_search_stops_when_cancelled() {
        let (_d, _o, root) = guest_project();
        let run = GuestRun::new(9006);
        guest_flag(9006).store(true, Ordering::SeqCst);
        assert_eq!(run_guest_search(&root, &guest_query("needle"), &|| run.stopped()).err().as_deref(), Some("cancelled"));
    }

    #[test]
    fn guest_regex_is_bounded() {
        let mut q = guest_query("(a{1000}){1000}");
        q.regex = true;
        assert_eq!(guest_regex(&q).err().as_deref(), Some("bad_pattern"));
    }

    fn plan(query: &str, is_regex: bool, replacement: &str, line: Option<usize>, text: &str) -> ReplacePlan {
        let r = GuestReplace { query: query.into(), case_sensitive: true, whole_word: false, regex: is_regex, replacement: replacement.into(), line, expect_version: None, expect_line: None };
        let re = build_regex(query, true, false, is_regex).unwrap();
        plan_replace(text, &re, &r).unwrap()
    }

    #[test]
    fn replace_plan_uses_utf16_offsets_across_crlf_lines() {
        let p = plan("x", false, "$1", None, "😀x\r\nax\n");
        assert_eq!(p.edits, vec![(2, 3, "$1".to_string()), (6, 7, "$1".to_string())]);
        assert_eq!(p.count, 2);
    }

    #[test]
    fn replace_plan_expands_like_js() {
        let e = |q: &str, rep: &str, t: &str| plan(q, true, rep, None, t).edits[0].2.clone();
        assert_eq!(e(r"(a)(b)", "$2$1", "ab"), "ba");
        assert_eq!(e(r"(a)", "$$ $& $9 $x", "a"), "$ a $9 $x");
        assert_eq!(e(r"(?P<n>a)", "[$<n>]", "a"), "[a]");
        assert_eq!(e(r"b", "$`|$'", "abc"), "a|c");
    }

    #[test]
    fn replace_plan_matches_per_line_and_can_take_one_line() {
        assert_eq!(plan("^a", true, "b", None, "a\na\n").count, 2);
        let p = plan("a", false, "b", Some(2), "a\na\n");
        assert_eq!(p.edits, vec![(2, 3, "b".to_string())]);
    }

    #[test]
    fn replace_plan_counts_what_the_search_shows_on_crlf_lines() {
        let text = "foo\r\nfoo\nfoo";
        let shown: usize = run("foo$", true, false, true, text).iter().map(|h| h.ranges.len()).sum();
        let p = plan("foo$", true, "X", None, text);
        assert_eq!((shown, p.count), (3, 3));
        assert_eq!(p.edits.iter().map(|e| (e.0, e.1)).collect::<Vec<_>>(), [(0, 3), (5, 8), (9, 12)]);
    }

    #[test]
    fn replace_plan_refuses_output_that_would_not_fit_one_update() {
        let r = GuestReplace { query: "a".into(), case_sensitive: true, whole_word: false, regex: false, replacement: "x".repeat(1024 * 1024), line: None, expect_version: None, expect_line: None };
        let re = build_regex("a", true, false, false).unwrap();
        assert_eq!(plan_replace(&"a".repeat(9), &re, &r).err().as_deref(), Some("too_large"));
    }

    #[cfg(unix)]
    #[test]
    fn read_text_refuses_fifos_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(read_text(&fifo)).unwrap());
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap(), None);
    }

    #[test]
    fn read_text_skips_a_file_over_the_limit_and_reads_one_at_it() {
        let dir = tempfile::tempdir().unwrap();
        let (big, fits) = (dir.path().join("big"), dir.path().join("fits"));
        std::fs::File::create(&big).unwrap().set_len(MAX_TEXT + 1).unwrap();
        std::fs::write(&fits, "a".repeat(MAX_TEXT as usize)).unwrap();
        assert_eq!(read_text(&big), None);
        assert_eq!(read_text(&fits).map(|t| t.len()), Some(MAX_TEXT as usize));
    }

    #[test]
    fn a_named_hidden_or_ignored_file_can_be_read_but_the_walk_leaves_it_out() {
        let (d, _o, root) = guest_project();
        std::fs::write(d.path().join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(d.path().join("ignored.txt"), "needle ignored\n").unwrap();
        std::fs::write(d.path().join(".env"), "needle=hidden\n").unwrap();
        let run = GuestRun::new(9007);
        let found = run_guest_search(&root, &guest_query("needle"), &|| run.stopped()).unwrap();
        assert_eq!(found.hits.iter().map(|h| h.file.as_str()).collect::<Vec<_>>(), ["src/a.txt"]);
        assert!(read_guest_file(&root, ".env").is_some());
        assert!(read_guest_file(&root, "ignored.txt").is_some());
        assert_eq!(read_guest_file(&root, ".git/config"), None);
        assert_eq!(read_guest_file(&root, "../secret.txt"), None);
        #[cfg(unix)]
        assert_eq!(read_guest_file(&root, "leak.txt"), None);
    }

    #[test]
    fn a_walk_over_its_limit_reports_truncation() {
        let (_d, _o, root) = guest_project();
        let (inc, exc) = build_mask("").unwrap();
        let opts = SearchOptions { query: String::new(), case_sensitive: false, whole_word: false, regex: false, mask: String::new(), files: vec![], max_results: 0 };
        let limit = WalkLimit { max: 0, deadline: std::time::Instant::now() + GUEST_DEADLINE, hit: Default::default() };
        assert!(candidates(&root, &opts, &inc, &exc, &|| false, Some(&limit)).unwrap().is_empty());
        assert!(limit.hit.get());
    }

    #[test]
    fn replace_refuses_text_the_guest_did_not_see() {
        let replace = |version: Option<String>, line: Option<usize>, expect_line: Option<String>| GuestReplace { query: "a".into(), case_sensitive: true, whole_word: false, regex: false, replacement: "b".into(), line, expect_version: version, expect_line };
        let text = "a one\na two\n";
        assert!(check_expected(text, &replace(Some(text_version(text)), None, None)).is_ok());
        assert_eq!(check_expected("a one\nchanged a\n", &replace(Some(text_version(text)), None, None)).err().as_deref(), Some("changed"));
        assert!(check_expected(text, &replace(None, Some(2), Some(text_version("a two")))).is_ok());
        assert_eq!(check_expected(text, &replace(None, Some(2), Some(text_version("a one")))).err().as_deref(), Some("changed"));
        assert_eq!(check_expected(text, &replace(None, Some(9), Some(text_version("a two")))).err().as_deref(), Some("changed"));
        assert_eq!(check_expected(text, &replace(None, None, None)).err().as_deref(), Some("changed"));
    }

    #[test]
    fn guest_hits_carry_versions_of_their_file_and_full_line() {
        let (d, _o, root) = guest_project();
        let long = format!("needle{}", "x".repeat(500));
        std::fs::write(d.path().join("src/a.txt"), format!("{long}\n")).unwrap();
        let run = GuestRun::new(9008);
        let r = run_guest_search(&root, &guest_query("needle"), &|| run.stopped()).unwrap();
        assert_eq!(r.hits[0].version.as_deref(), Some(text_version(&long).as_str()));
        assert_eq!(r.versions["src/a.txt"], text_version(&format!("{long}\n")));
    }

    #[test]
    fn guest_write_needs_the_version_it_was_planned_for() {
        let (d, _o, root) = guest_project();
        let file = d.path().join("src/a.txt");
        assert_eq!(write_guest_file(&root, "src/a.txt", &text_version("other"), "new").err().as_deref(), Some("changed"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "needle here\n");
        write_guest_file(&root, "src/a.txt", &text_version("needle here\n"), "n\n").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "n\n");
    }

    #[cfg(unix)]
    #[test]
    fn guest_write_keeps_mode_and_symlink_and_refuses_hard_links_and_escapes() {
        use std::os::unix::fs::PermissionsExt;
        let (d, o, root) = guest_project();
        let file = d.path().join("src/a.txt");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o750)).unwrap();
        write_guest_file(&root, "inner.txt", &text_version("needle here\n"), "via link\n").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "via link\n");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o750);
        assert!(std::fs::symlink_metadata(d.path().join("inner.txt")).unwrap().file_type().is_symlink());

        let secret = o.path().join("secret.txt");
        std::fs::hard_link(&secret, d.path().join("alias.txt")).unwrap();
        assert_eq!(check_guest_write(&root, "alias.txt").err().as_deref(), Some("hardlinked"));
        assert_eq!(write_guest_file(&root, "alias.txt", &text_version("needle outside\n"), "x").err().as_deref(), Some("hardlinked"));
        assert_eq!(write_guest_file(&root, "leak.txt", &text_version("needle outside\n"), "x").err().as_deref(), Some("unavailable"));
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "needle outside\n");
    }

    #[test]
    fn mask_include_exclude() {
        let (inc, exc) = build_mask("*.rs, !target/**; src/*.ts").unwrap();
        let (inc, exc) = (inc.unwrap(), exc.unwrap());
        assert!(inc.is_match("main.rs"));
        assert!(inc.is_match("a/b/lib.rs"));
        assert!(inc.is_match("src/x.ts"));
        assert!(!inc.is_match("lib/x.ts"));
        assert!(!inc.is_match("a.py"));
        assert!(exc.is_match("target/debug/x.rs"));
        assert!(!exc.is_match("src/target.rs"));
    }

    #[test]
    fn mask_bare_matches_anywhere() {
        let (inc, exc) = build_mask("*.py").unwrap();
        let inc = inc.unwrap();
        assert!(exc.is_none());
        assert!(inc.is_match("a/b/c.py"));
        assert!(inc.is_match("c.py"));
        assert!(!inc.is_match("c.pyc"));
    }

    #[test]
    fn mask_empty_and_invalid() {
        let (inc, exc) = build_mask("").unwrap();
        assert!(inc.is_none() && exc.is_none());
        let (inc, exc) = build_mask(" , ;").unwrap();
        assert!(inc.is_none() && exc.is_none());
        assert!(build_mask("[").is_err());
    }

    #[test]
    fn utf16_columns() {
        let s = "äö😀x";
        let b = s.find('x').unwrap();
        assert_eq!(b, 8);
        assert_eq!(utf16_col(s, b), 4);
        assert_eq!(utf16_col(s, 0), 0);
    }

    #[test]
    fn literal_is_escaped() {
        let h = run("a.b(", true, false, false, "axb(\na.b(c\n");
        assert_eq!(ranges(&h), vec![(2, vec![(0, 4)])]);
        assert_eq!(h[0].text, "a.b(c");
        assert_eq!(h[0].file, "f");
    }

    #[test]
    fn regex_mode() {
        let h = run(r"b\d+", true, false, true, "b1 b22 bx");
        assert_eq!(ranges(&h), vec![(1, vec![(0, 2), (3, 6)])]);
        assert!(build_regex("(", true, false, true).is_err());
    }

    #[test]
    fn whole_word() {
        let h = run("foo", true, true, false, "foobar\nfoo bar\nx.foo()");
        assert_eq!(ranges(&h), vec![(2, vec![(0, 3)]), (3, vec![(2, 5)])]);
    }

    #[test]
    fn whole_word_unicode() {
        let h = run("Größe", true, true, false, "Größenordnung\ndie Größe ist");
        assert_eq!(ranges(&h), vec![(2, vec![(4, 9)])]);
        // A prefix must not match inside an umlaut word.
        assert!(run("Gr", true, true, false, "Größe").is_empty());
    }

    #[test]
    fn case_insensitive() {
        assert_eq!(ranges(&run("hello", false, false, false, "HeLLo hello")), vec![(1, vec![(0, 5), (6, 11)])]);
        assert!(run("hello", true, false, false, "HeLLo").is_empty());
        assert_eq!(ranges(&run("größe", false, false, false, "GRÖßE")).len(), 1);
    }

    #[test]
    fn empty_matches_ignored() {
        let h = run("a*", true, false, true, "bab\nxyz\naa");
        assert_eq!(ranges(&h), vec![(1, vec![(1, 2)]), (3, vec![(0, 2)])]);
    }

    #[test]
    fn max_results_truncates() {
        let re = build_regex("x", true, false, false).unwrap();
        let mut total = 0;
        let (h, t) = match_text(&re, "f", "x\nxxx\nx\n", &mut total, 2);
        assert!(t);
        assert_eq!(h.len(), 2);
        assert_eq!(total, 4);
        // Total carries over from previous files.
        let mut total = 5;
        let (h, t) = match_text(&re, "f", "x\n", &mut total, 6);
        assert!(t);
        assert_eq!(h.len(), 1);
        let mut total = 0;
        let (h, t) = match_text(&re, "f", "x\nx\n", &mut total, 10);
        assert!(!t);
        assert_eq!((h.len(), total), (2, 2));
    }

    #[test]
    fn long_line_capped_at_400_chars() {
        let line = format!("{}needle", "ä".repeat(500));
        let h = run("needle", true, false, false, &line);
        assert_eq!(h[0].text.chars().count(), 400);
        // Ranges still refer to the full line.
        assert_eq!(h[0].ranges, vec![(500, 506)]);
    }
}
