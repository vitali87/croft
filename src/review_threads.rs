//! Turning GitHub review threads into the editor's comment boxes (#366).
//!
//! The navigator's comment boxes — unnumbered blocks between the lines they
//! belong to, with a reply field and `F4` to hop — are already the UI a code
//! review needs. This maps GitHub's review-comment JSON onto them.
//!
//! # Why `line` can be null, and why that is the whole problem
//!
//! GitHub anchors a review comment to a line in the diff at the time it was
//! written. When the branch moves under it, the comment becomes OUTDATED and
//! the API reports `line: null` while keeping `original_line`. Both fields
//! matter and they mean different things:
//!
//! * `line` — where the comment is NOW. Trustworthy.
//! * `original_line` — where it was when written. A guess about today.
//!
//! Rendering an outdated comment at `original_line` silently attaches
//! someone's objection to whatever code now occupies that number, which may
//! be a different function entirely. So an outdated thread is anchored but
//! MARKED, never anchored silently — the reviewer needs to know the line
//! under it is not the line the comment was about.
//!
//! A thread with neither line is not placeable at all. It is reported as
//! file-level rather than dropped: a comment nobody can see is worse than
//! one shown at the top of the file with a note saying where it belongs.

/// Where a review thread belongs in the buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// The comment's line is current: hang the box under this 0-based line.
    At(usize),
    /// The branch moved under it. The line is a best guess from
    /// `original_line`, and the box must say so.
    Outdated(usize),
    /// No line at all — a review comment on the file rather than a line.
    FileLevel,
}

/// One review thread, as croft needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub path: String,
    pub anchor: Anchor,
    /// Whether the thread is resolved.
    ///
    /// NOT available from the REST comments endpoint — verified against the
    /// live API, where no field matching `resolv` exists on a review
    /// comment. Resolution lives only on GraphQL's `reviewThreads.isResolved`,
    /// which is a different query keyed on threads rather than comments.
    ///
    /// So this is populated by the CALLER when it has that data, and is
    /// `false` otherwise. It defaults to unresolved rather than resolved
    /// because the wrong default here hides live objections behind a dimmed
    /// box — the one outcome a review tool must not produce.
    pub resolved: bool,
}

/// Parse `gh api repos/O/R/pulls/N/comments` output into threads.
///
/// Skips entries croft cannot place a box for at all — one with no `path`
/// is not about a file. Everything else is kept, because a review comment
/// the reviewer never sees is the failure this feature exists to prevent.
pub fn parse_threads(json: &str) -> Vec<Thread> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    // A reply is its own comment object carrying `in_reply_to_id`; it joins
    // its root's box as a further paragraph, so a conversation reads as one
    // thread and a reply posts to the root it belongs to.
    let mut roots: Vec<Thread> = Vec::new();
    let mut replies: Vec<(u64, String, String)> = Vec::new();
    for v in items {
        match v.get("in_reply_to_id").and_then(serde_json::Value::as_u64) {
            Some(root) => {
                if let Some(t) = thread_from(v) {
                    replies.push((root, t.author, t.body));
                }
            }
            None => roots.extend(thread_from(v)),
        }
    }
    for (root, author, body) in replies {
        if let Some(t) = roots.iter_mut().find(|t| t.id == root) {
            t.body.push_str(&format!("\n\n{author}: {body}"));
        }
    }
    roots
}

/// Resolution state and GraphQL node id per thread, keyed by the thread's
/// first comment's REST id, from [`THREADS_QUERY`]'s output.
pub fn parse_thread_states(json: &str) -> std::collections::HashMap<u64, (String, bool)> {
    let mut out = std::collections::HashMap::new();
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return out;
    };
    let nodes = v
        .pointer("/data/repository/pullRequest/reviewThreads/nodes")
        .and_then(serde_json::Value::as_array);
    for n in nodes.into_iter().flatten() {
        let id = n.get("id").and_then(serde_json::Value::as_str);
        let resolved = n.get("isResolved").and_then(serde_json::Value::as_bool);
        let first = n
            .pointer("/comments/nodes/0/databaseId")
            .and_then(serde_json::Value::as_u64);
        if let (Some(id), Some(resolved), Some(first)) = (id, resolved, first) {
            out.insert(first, (id.to_string(), resolved));
        }
    }
    out
}

/// GraphQL for each review thread's node id, resolution and first comment.
/// Takes `$owner`, `$repo` and `$number`.
/// Paged: `$after` is the previous page's end cursor (omit it for the
/// first page), and [`next_page`] says whether another page follows.
pub const THREADS_QUERY: &str = "query($owner:String!,$repo:String!,$number:Int!,$after:String){repository(owner:$owner,name:$repo){pullRequest(number:$number){reviewThreads(first:100,after:$after){pageInfo{hasNextPage endCursor}nodes{id isResolved comments(first:1){nodes{databaseId}}}}}}}";

/// The cursor for the page after this [`THREADS_QUERY`] result, if any.
pub fn next_page(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let info = v.pointer("/data/repository/pullRequest/reviewThreads/pageInfo")?;
    if info.get("hasNextPage")?.as_bool()? {
        info.get("endCursor")?.as_str().map(str::to_string)
    } else {
        None
    }
}

/// The GraphQL mutation that resolves (or unresolves) thread `$id`.
pub fn resolve_mutation(resolve: bool) -> &'static str {
    if resolve {
        "mutation($id:ID!){resolveReviewThread(input:{threadId:$id}){thread{isResolved}}}"
    } else {
        "mutation($id:ID!){unresolveReviewThread(input:{threadId:$id}){thread{isResolved}}}"
    }
}

/// What an exported navigator comment starts with unless
/// `review_ai_prefix` says otherwise, so reviewers know which comments a
/// model wrote.
pub const DEFAULT_AI_PREFIX: &str = "[AI, croft navigator] ";

/// A comment written in croft and not yet submitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingComment {
    /// Repo-relative path, forward slashes.
    pub path: String,
    /// 0-based buffer line.
    pub line: usize,
    pub body: String,
}

/// The verdict a review is submitted with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    Comment,
    Approve,
    RequestChanges,
}

impl ReviewEvent {
    pub fn api_name(self) -> &'static str {
        match self {
            Self::Comment => "COMMENT",
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }
}

/// The new-file line numbers (1-based) a review may comment on in `path`,
/// read from the PR's unified diff: the added and context lines of its
/// hunks. GitHub refuses a whole review if one comment falls outside them.
pub fn commentable_lines(diff: &str, path: &str) -> std::collections::HashSet<usize> {
    let mut out = std::collections::HashSet::new();
    let mut in_file = false;
    // Between `diff --git` and the first hunk: only there is `+++ ` a file
    // header. Inside a hunk it is an added line that reads `++ ...`.
    let mut in_header = false;
    let mut line = 0usize;
    for l in diff.lines() {
        if l.starts_with("diff --git ") {
            in_file = false;
            in_header = true;
            line = 0;
            continue;
        }
        if in_header && let Some(rest) = l.strip_prefix("+++ ") {
            let name = diff_path(rest);
            in_file = name.strip_prefix("b/").unwrap_or(&name) == path;
            continue;
        }
        // Every file's first hunk ends its header, the skipped files' too:
        // otherwise an added `+++ b/x` line inside one would read as a
        // header and point its later hunks at `x`.
        if l.starts_with("@@ ") {
            in_header = false;
        }
        if !in_file {
            continue;
        }
        if let Some(h) = l.strip_prefix("@@ ") {
            // `@@ -a,b +c,d @@`: new-side hunk starts at c.
            line = h
                .split_whitespace()
                .find_map(|t| t.strip_prefix('+'))
                .and_then(|t| t.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            continue;
        }
        if line == 0 {
            continue;
        }
        match l.chars().next() {
            Some('+') | Some(' ') => {
                out.insert(line);
                line += 1;
            }
            Some('-') | Some('\\') => {}
            _ => {
                out.insert(line);
                line += 1;
            }
        }
    }
    out
}

/// A path as a diff header writes it: git ends a name holding a space with
/// a tab, and C-quotes one with a quote, backslash or non-ASCII byte
/// (`"b/caf\303\251.rs"`).
fn diff_path(raw: &str) -> String {
    let raw = raw.trim_end_matches('\t');
    let Some(inner) = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) else {
        return raw.to_string();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut it = inner.bytes().peekable();
    while let Some(b) = it.next() {
        if b != b'\\' {
            bytes.push(b);
            continue;
        }
        match it.next() {
            Some(d @ b'0'..=b'7') => {
                let mut v = u32::from(d - b'0');
                for _ in 0..2 {
                    if let Some(&n @ b'0'..=b'7') = it.peek() {
                        v = v * 8 + u32::from(n - b'0');
                        it.next();
                    }
                }
                bytes.push(v as u8);
            }
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(b'a') => bytes.push(7),
            Some(b'b') => bytes.push(8),
            Some(b'f') => bytes.push(12),
            Some(b'v') => bytes.push(11),
            Some(c) => bytes.push(c),
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The body of `POST /pulls/N/reviews`. Pending comments on lines the diff
/// covers go inline; the rest are listed in the summary with their place,
/// so nothing written is lost and GitHub doesn't refuse the review.
pub fn review_payload(
    event: ReviewEvent,
    summary: &str,
    pending: &[PendingComment],
    commentable: &dyn Fn(&str, usize) -> bool,
) -> serde_json::Value {
    let (inline, off): (Vec<&PendingComment>, Vec<&PendingComment>) = pending
        .iter()
        .partition(|c| commentable(&c.path, c.line + 1));
    let mut body = summary.trim().to_string();
    if !off.is_empty() {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str("Comments on lines outside the diff:\n");
        for c in &off {
            body.push_str(&format!("\n- `{}:{}`: {}", c.path, c.line + 1, c.body));
        }
    }
    serde_json::json!({
        "event": event.api_name(),
        "body": body,
        "comments": inline.iter().map(|c| serde_json::json!({
            "path": c.path,
            "line": c.line + 1,
            "side": "RIGHT",
            "body": c.body,
        })).collect::<Vec<_>>(),
    })
}

/// One comment object to a [`Thread`].
fn thread_from(v: &serde_json::Value) -> Option<Thread> {
    let path = v.get("path")?.as_str()?.to_string();
    let id = v.get("id").and_then(serde_json::Value::as_u64)?;
    let author = v
        .get("user")
        .and_then(|u| u.get("login"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("someone")
        .to_string();
    let body = v
        .get("body")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    Some(Thread {
        id,
        author,
        body,
        path,
        anchor: anchor_of(v),
        // The REST endpoint carries no resolution state at all, so this is
        // read opportunistically: a caller that has merged in GraphQL's
        // `isResolved` can put it on the object, and one that has not gets
        // `false`. Unresolved is the safe default — the opposite hides a
        // live objection behind a dimmed box.
        resolved: v
            .get("resolved")
            .or_else(|| v.get("isResolved"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    })
}

/// Where a comment object anchors.
///
/// `line` is 1-based in the API and 0-based in the buffer, so every path
/// converts once here rather than at each call site — two conversions is
/// how an off-by-one reaches the screen.
fn anchor_of(v: &serde_json::Value) -> Anchor {
    let num = |k: &str| v.get(k).and_then(serde_json::Value::as_u64);
    // A CURRENT line wins outright. GitHub sets it to null once the branch
    // has moved under the comment.
    if let Some(line) = num("line").filter(|n| *n > 0) {
        return Anchor::At((line - 1) as usize);
    }
    // Outdated: place it where it WAS, and say so. Silently using this as
    // if it were current attaches someone's objection to whatever code now
    // occupies that number.
    if let Some(line) = num("original_line").filter(|n| *n > 0) {
        return Anchor::Outdated((line - 1) as usize);
    }
    Anchor::FileLevel
}

impl Thread {
    /// The box's title row: who, and whether it can be trusted to be here.
    ///
    /// Takes the buffer's length because a clamped thread has to say where
    /// it really was.
    ///
    /// Two outdated threads at lines 5000 and 6000 of a 100-line file both
    /// clamp onto the last line, and stacked boxes give no hint that their
    /// anchors were 900 lines apart. Naming the original line is the only
    /// thing that distinguishes them.
    pub fn title_for(&self, buffer_lines: usize) -> String {
        let mut t = self.author.clone();
        if self.resolved {
            t.push_str(" \u{b7} resolved");
        }
        if matches!(self.anchor, Anchor::Outdated(_)) {
            // Named in the title rather than only in a colour, because a
            // reviewer skimming boxes reads titles and a colour is exactly
            // what a screenshot or a colour-blind reader loses.
            t.push_str(" \u{b7} outdated");
        }
        // Clamped: say where it was, or two threads from far apart stack on
        // the last line indistinguishably. Applies to a CURRENT anchor too,
        // not just an outdated one: the buffer is whatever the user has
        // edited it to since loading, so any line can end up past the end.
        if let Anchor::At(line) | Anchor::Outdated(line) = self.anchor
            && line >= buffer_lines
        {
            t.push_str(&format!(" \u{b7} was line {}", line + 1));
        }
        if matches!(self.anchor, Anchor::FileLevel) {
            t.push_str(" \u{b7} on the file");
        }
        t
    }

    /// The 0-based line to hang the box under, clamped to the buffer.
    ///
    /// Clamped because an outdated line can point past the end of a file
    /// that has since shrunk, and a box at line 4000 of a 100-line file is
    /// invisible — which is the same as losing the comment.
    pub fn box_line(&self, buffer_lines: usize) -> usize {
        let last = buffer_lines.saturating_sub(1);
        match self.anchor {
            Anchor::At(l) | Anchor::Outdated(l) => l.min(last),
            Anchor::FileLevel => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parsing review threads (#366): current vs outdated anchors, replies
    /// joining their root, file-level and resolved entries, multi-file paths,
    /// and graceful degradation on missing or malformed payloads.
    #[test]
    fn parse_threads_anchors_replies_resolution_and_degradation() {
        let json = r#"[
          {"id":1,"path":"src/a.rs","line":42,"original_line":10,
           "user":{"login":"ada"},"body":"why?"},
          {"id":2,"path":"src/a.rs","line":42,"in_reply_to_id":1,
           "user":{"login":"bob"},"body":"because"},
          {"id":3,"path":"src/a.rs","line":null,"original_line":7,
           "user":{"login":"bob"},"body":"stale point"},
          {"id":4,"path":"src/b.rs","line":null,"original_line":null,
           "user":{"login":"cy"},"body":"whole-file thought"},
          {"id":5,"path":"src/b.rs","line":5,"resolved":true,
           "user":{"login":"eve"},"body":"done"}
        ]"#;
        let threads = parse_threads(json);
        assert_eq!(threads.len(), 4);

        // Current: `line` wins over `original_line`, converts to 0-based, and folds replies.
        assert_eq!(threads[0].path, "src/a.rs");
        assert_eq!(threads[0].anchor, Anchor::At(41));
        assert_eq!(threads[0].body, "why?\n\nbob: because");
        assert!(!threads[0].title_for(usize::MAX).contains("outdated"));

        // Outdated: placed from `original_line` and marked in its title.
        assert_eq!(threads[1].anchor, Anchor::Outdated(6));
        assert!(threads[1].title_for(usize::MAX).contains("outdated"));
        assert!(threads[1].title_for(usize::MAX).contains("bob"));

        // File-level: unplaceable comment goes to line 0 with a note, never dropped.
        assert_eq!(threads[2].path, "src/b.rs");
        assert_eq!(threads[2].anchor, Anchor::FileLevel);
        assert_eq!(threads[2].box_line(100), 0);
        assert!(threads[2].title_for(usize::MAX).contains("on the file"));

        // Resolved: still kept and marked as resolved.
        assert!(threads[3].resolved);
        assert!(threads[3].title_for(usize::MAX).contains("resolved"));

        // Sparse fields degrade with safe defaults; line 0 counts as no line.
        let sparse = &parse_threads(r#"[{"id":5,"path":"src/d.rs","line":3}]"#)[0];
        assert_eq!(sparse.anchor, Anchor::At(2));
        assert_eq!(sparse.author, "someone");
        assert_eq!(sparse.body, "");
        assert!(!sparse.resolved);
        let zero = &parse_threads(r#"[{"id":7,"path":"x","line":0,"original_line":0}]"#)[0];
        assert_eq!(zero.anchor, Anchor::FileLevel);

        for (label, raw) in [
            ("missing path", r#"[{"id":6,"line":3}]"#),
            ("invalid json", "not json"),
            ("non-array json", r#"{"message":"Not Found"}"#),
            ("empty list", "[]"),
        ] {
            assert!(parse_threads(raw).is_empty(), "{label}");
        }
    }

    /// A REAL payload from the REST endpoint, trimmed but not reshaped.
    ///
    /// Captured from `gh api repos/vitali87/croft/pulls/450/comments`. Two
    /// things it establishes that a hand-written fixture cannot: an outdated
    /// comment really does arrive as `line: null` with `original_line` set,
    /// and there is NO `resolved` field on this endpoint at all — resolution
    /// lives only on GraphQL's `reviewThreads.isResolved`. A fixture I
    /// invented would have agreed with my model of the API rather than with
    /// the API.
    #[test]
    fn a_real_rest_payload_parses_as_expected() {
        let json = r#"[{
          "url":"https://api.github.com/repos/vitali87/croft/pulls/comments/3892863850",
          "pull_request_review_id":5064512228,
          "id":3892863850,
          "diff_hunk":"@@ -18,6 +18,7 @@ src/",
          "path":"docs/ARCHITECTURE.md",
          "position":1,
          "original_position":4,
          "line":null,
          "original_line":21,
          "user":{"login":"coderabbitai[bot]"},
          "body":"Describe the current text-result interface."
        }]"#;
        let t = &parse_threads(json)[0];
        assert_eq!(t.path, "docs/ARCHITECTURE.md");
        assert_eq!(t.author, "coderabbitai[bot]");
        assert_eq!(
            t.anchor,
            Anchor::Outdated(20),
            "a null `line` with `original_line` is the outdated case"
        );
        assert!(t.title_for(usize::MAX).contains("outdated"));
        assert!(
            !t.resolved,
            "the REST endpoint carries no resolution state, and unresolved \
             is the safe default"
        );
        // `position` is a DIFF offset, not a file line — using it as one
        // would place this comment at line 0 instead of 20.
        assert_ne!(t.box_line(100), 0);
    }

    /// Clamped and unclamped thread titles and `box_line` positions across
    /// current, outdated, file-level, and resolved anchors.
    #[test]
    fn thread_title_and_box_line_clamping_across_anchor_kinds() {
        let mk = |anchor, resolved| Thread {
            id: 1,
            author: String::from("ada"),
            body: String::new(),
            path: String::from("a.rs"),
            anchor,
            resolved,
        };
        let cases = [
            ("current in-bounds", mk(Anchor::At(9), false), 100, 9, "ada"),
            (
                "current clamped",
                mk(Anchor::At(9), false),
                3,
                2,
                "ada \u{b7} was line 10",
            ),
            (
                "outdated in-bounds",
                mk(Anchor::Outdated(5000), false),
                9000,
                5000,
                "ada \u{b7} outdated",
            ),
            (
                "outdated clamped far",
                mk(Anchor::Outdated(5000), false),
                100,
                99,
                "ada \u{b7} outdated \u{b7} was line 5001",
            ),
            (
                "outdated clamped near",
                mk(Anchor::Outdated(6000), false),
                100,
                99,
                "ada \u{b7} outdated \u{b7} was line 6001",
            ),
            (
                "outdated empty buffer",
                mk(Anchor::Outdated(3999), false),
                0,
                0,
                "ada \u{b7} outdated \u{b7} was line 4000",
            ),
            (
                "file-level",
                mk(Anchor::FileLevel, false),
                100,
                0,
                "ada \u{b7} on the file",
            ),
            (
                "resolved current",
                mk(Anchor::At(4), true),
                100,
                4,
                "ada \u{b7} resolved",
            ),
        ];
        for (label, thread, buf_lines, want_line, want_title) in cases {
            assert_eq!(thread.box_line(buf_lines), want_line, "{label}: box_line");
            assert_eq!(thread.title_for(buf_lines), want_title, "{label}: title");
        }
    }

    /// GraphQL thread resolution states keyed by first comment and cursor
    /// pagination through `THREADS_QUERY`.
    #[test]
    fn graphql_thread_states_and_pagination() {
        let states_json = r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[
          {"id":"PRRT_a","isResolved":true,"comments":{"nodes":[{"databaseId":11}]}},
          {"id":"PRRT_b","isResolved":false,"comments":{"nodes":[{"databaseId":12}]}}
        ]}}}}}"#;
        let s = parse_thread_states(states_json);
        assert_eq!(s.get(&11), Some(&(String::from("PRRT_a"), true)));
        assert_eq!(s.get(&12).map(|x| x.1), Some(false));
        assert!(parse_thread_states("not json").is_empty());

        let more = r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"pageInfo":{"hasNextPage":true,"endCursor":"C1"},"nodes":[]}}}}}"#;
        let last = r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"pageInfo":{"hasNextPage":false,"endCursor":"C2"},"nodes":[]}}}}}"#;
        assert_eq!(next_page(more).as_deref(), Some("C1"));
        assert_eq!(next_page(last), None);
        assert!(THREADS_QUERY.contains("after:$after"));
    }

    /// Unified diff commentable-line extraction (multi-hunk, spaced and
    /// C-quoted UTF-8 paths, `+++` lines inside hunks) and `review_payload`
    /// moving off-diff comments into the review summary.
    #[test]
    fn diff_commentable_lines_and_review_payload() {
        let diff = "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1,3 +1,4 @@\n a\n-b\n+c\n+d\n e\n@@ -20,2 +21,2 @@ fn f()\n x\n+y\ndiff --git a/z.rs b/z.rs\n--- a/z.rs\n+++ b/z.rs\n@@ -1 +1 @@\n+q\n";
        let mut got: Vec<usize> = commentable_lines(diff, "x.rs").into_iter().collect();
        got.sort();
        assert_eq!(got, [1, 2, 3, 4, 21, 22]);
        assert_eq!(commentable_lines(diff, "z.rs").len(), 1);
        assert!(commentable_lines(diff, "nope.rs").is_empty());

        let spaced = "diff --git a/my file.rs b/my file.rs\n--- a/my file.rs\t\n+++ b/my file.rs\t\n@@ -1,1 +1,2 @@\n a\n+b\n";
        assert_eq!(commentable_lines(spaced, "my file.rs").len(), 2);
        let quoted = "diff --git \"a/caf\\303\\251.rs\" \"b/caf\\303\\251.rs\"\n--- \"a/caf\\303\\251.rs\"\n+++ \"b/caf\\303\\251.rs\"\n@@ -1,1 +1,1 @@\n-a\n+b\n";
        assert_eq!(commentable_lines(quoted, "café.rs").len(), 1);
        let plus = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,1 +1,3 @@\n a\n+++ b\n+c\n";
        assert_eq!(
            commentable_lines(plus, "x"),
            [1, 2, 3].into_iter().collect()
        );
        let other = "diff --git a/o b/o\n--- a/o\n+++ b/o\n@@ -1,1 +1,2 @@\n a\n+++ b/target.rs\n@@ -9,1 +10,1 @@\n z\n";
        assert!(commentable_lines(other, "target.rs").is_empty());

        let pending = [
            PendingComment {
                path: "a.rs".into(),
                line: 4,
                body: "inline".into(),
            },
            PendingComment {
                path: "a.rs".into(),
                line: 99,
                body: "far away".into(),
            },
        ];
        let v = review_payload(
            ReviewEvent::RequestChanges,
            "Looks close.",
            &pending,
            &|_, l| l == 5,
        );
        assert_eq!(v["event"], "REQUEST_CHANGES");
        assert_eq!(v["comments"].as_array().unwrap().len(), 1);
        assert_eq!(v["comments"][0]["line"], 5);
        assert_eq!(v["comments"][0]["side"], "RIGHT");
        let body = v["body"].as_str().unwrap();
        assert!(body.starts_with("Looks close."));
        assert!(body.contains("`a.rs:100`: far away"), "{body}");
    }
}
