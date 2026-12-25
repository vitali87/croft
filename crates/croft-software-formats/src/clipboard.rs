/// Read the host system clipboard as text.
///
/// On macOS, prefer NSPasteboard directly. That avoids spawning `pbpaste`
/// from croft's already-threaded TUI process, which is both slower and more
/// brittle under macOS's fork-safety rules.
///
/// On Linux, tries `wl-paste`, `xclip`, then `xsel` in that fixed order.
pub fn read_string() -> Option<String> {
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::in_test_harness() && !test_clip::real_clipboard_opt_in() {
        return test_clip::mock_read();
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(s) = macos::read_string_native() {
            return Some(s);
        }
        read_pbpaste()
    }
    #[cfg(target_os = "linux")]
    {
        linux::read_string()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn read_pbpaste() -> Option<String> {
    // Bounded like the Linux helpers (#2771): this runs on the UI thread,
    // and a pasteboard service that never answers would freeze croft.
    helper::read_via(&["pbpaste"], fallback_deadline())
}

/// The time a macOS fallback helper may take, as the Linux helpers have.
#[cfg(target_os = "macos")]
fn fallback_deadline() -> std::time::Instant {
    std::time::Instant::now() + std::time::Duration::from_secs(2)
}

/// Put `text` on the host system clipboard as UTF-8 plain text. Returns
/// `true` when the write was acknowledged by the OS pasteboard.
///
/// On macOS we go straight to `NSPasteboard.setString:forType:` so the
/// embedded TUI's Cmd+C lands on the system clipboard with the same
/// guarantees as a native Cocoa app — independent of whether the host
/// terminal (iTerm2 etc.) chooses to honour OSC 52, which empirically
/// it does not in every environment even with `AllowClipboardAccess` set.
/// `pbcopy` is the second fall-back so we cover the case where the
/// objc runtime resolves but `NSPasteboard` rejects the write for some
/// sandboxing reason.
///
/// On Linux, tries `wl-copy`, `xclip`, then `xsel` in that fixed order.
/// Returns `false` only when none of those tools are available, in which
/// case the caller falls back to OSC 52 (useful for remote SSH sessions).
pub fn write_string(text: &str) -> bool {
    // NSPasteboard / NSString cannot carry an embedded NUL — `stringWithUTF8String:`
    // truncates at the first 0x00 — and silently truncating user data is far
    // worse than refusing the write. Reject up front so the caller can decide
    // what to do (terminal selection text already maps NUL to space in
    // `extract_selection_text`, so this branch is defensive, not load-bearing).
    if text.as_bytes().contains(&0) {
        return false;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::in_test_harness() && !test_clip::real_clipboard_opt_in() {
        return test_clip::mock_write(text);
    }
    #[cfg(target_os = "macos")]
    {
        if macos::write_string_native(text) {
            return true;
        }
        write_pbcopy(text)
    }
    #[cfg(target_os = "linux")]
    {
        linux::write_string(text)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// What croft itself last copied, for a paste inside croft to fall back on
/// where the host clipboard can't be read (#933). On a Linux host with no
/// `wl-paste`, `xclip` or `xsel`, which is any SSH server, a copy reaches
/// the user's own machine by OSC 52, and nothing can read that back, so
/// Ctrl+V and vim's `p` came up empty after every copy and yank.
///
/// One for the whole process, as the host clipboard is: a copy is seen by
/// every paste, whichever thread made it.
static LAST_COPY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Keep `text` as croft's last copy, for [`last_copy`].
pub fn remember_copy(text: &str) {
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::in_test_harness() {
        test_clip::remember_copy(text);
        return;
    }
    if let Ok(mut last) = LAST_COPY.lock() {
        *last = Some(text.to_owned());
    }
}

/// The text croft last copied, if it copied anything yet (#933).
pub fn last_copy() -> Option<String> {
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::in_test_harness() {
        return test_clip::last_copy();
    }
    LAST_COPY.lock().ok().and_then(|last| last.clone())
}

/// Build the OSC 52 escape sequence that asks the host terminal to put
/// `text` on the system clipboard.
pub fn osc52_copy_seq(text: &str) -> Vec<u8> {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut out = Vec::with_capacity(encoded.len() + 8);
    out.extend_from_slice(b"\x1b]52;c;");
    out.extend_from_slice(encoded.as_bytes());
    out.push(0x07);
    out
}

/// Copy `text` by OSC 52: escape bytes on stdout that ask the terminal croft
/// draws in to set the clipboard of the machine that terminal runs on. Best
/// effort, since whether the terminal acts on them is its choice. Under test
/// the request is only recorded, so a test run never sets the developer's
/// clipboard through the terminal it runs in.
pub fn send_osc52(text: &str) {
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::in_test_harness() {
        test_clip::record_osc52(text);
        return;
    }
    use std::io::Write;
    let bytes = osc52_copy_seq(text);
    let mut out = std::io::stdout();
    let _ = out.write_all(&bytes);
    let _ = out.flush();
}

#[cfg(target_os = "linux")]
mod linux {
    /// Write `text` to the system clipboard on Linux.
    ///
    /// Tries `wl-copy`, then `xclip`, then `xsel`. Returns `true`
    /// when one of them succeeded. Returns `false` when none are installed,
    /// which happens in headless SSH sessions — the caller sends OSC 52 then.
    pub fn write_string(text: &str) -> bool {
        // One deadline for the whole copy, fallbacks included, as for paste.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        super::helper::write_via(&["wl-copy"], text, deadline)
            || super::helper::write_via(&["xclip", "-selection", "clipboard"], text, deadline)
            || super::helper::write_via(&["xsel", "--clipboard", "--input"], text, deadline)
    }

    /// Read text from the system clipboard on Linux.
    ///
    /// Tries `wl-paste`, then `xclip`, then `xsel`.
    pub fn read_string() -> Option<String> {
        // `--no-newline`: wl-paste appends `\n` to text otherwise. `--type
        // text`: any text type, never an image's bytes when an image is on
        // the clipboard.
        // One deadline for the whole paste, fallbacks included: a fresh
        // budget per program let three hung readers freeze croft for 6s.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        super::helper::read_via(&["wl-paste", "--no-newline", "--type", "text"], deadline)
            .or_else(|| {
                super::helper::read_via(&["xclip", "-selection", "clipboard", "-o"], deadline)
            })
            .or_else(|| super::helper::read_via(&["xsel", "--clipboard", "--output"], deadline))
    }
}

/// Copy and paste through a helper program, to a deadline: the Linux
/// clipboard tools, and `pbcopy` and `pbpaste` on macOS when the pasteboard
/// cannot be reached directly.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod helper {
    use std::process::Command;

    /// How the copy and paste helpers run: in a group of their own, so at
    /// the deadline croft kills a child the helper forked along with it
    /// (one left holding the pipe kept croft waiting, and its late write
    /// raised SIGPIPE), while what a helper leaves after a clean exit is
    /// kept: `xclip` and `wl-copy` leave a process serving the selection.
    fn bounded(stdout: crate::proc::Keep, deadline: std::time::Instant) -> crate::proc::Bounded {
        crate::proc::Bounded {
            stdout,
            stderr: crate::proc::Keep::Nothing,
            apart: crate::proc::Apart::Group,
            limit: deadline.saturating_duration_since(std::time::Instant::now()),
            retry_busy: false,
        }
    }

    pub(super) fn write_via(argv: &[&str], text: &str, deadline: std::time::Instant) -> bool {
        // Bounded by `deadline`, through the program's exit (#1154): a copy
        // runs on the UI thread, and a helper that never exits (xclip on an
        // X display that never answers) froze croft for good. The text is
        // written only as fast as the helper reads it, so one that never
        // reads it cannot block croft either.
        if std::time::Instant::now() >= deadline {
            return false;
        }
        bounded(crate::proc::Keep::Nothing, deadline)
            .run_fed(Command::new(argv[0]).args(&argv[1..]), text.as_bytes())
            // A helper that exits before taking all of the text did not copy
            // it, whatever its status says.
            .is_ok_and(|ran| ran.took_input && ran.status.success())
    }

    pub(super) fn read_via(argv: &[&str], deadline: std::time::Instant) -> Option<String> {
        // Bounded by `deadline`, through the program's exit: a paste runs on
        // the UI thread, and a clipboard owner that never answers (a hung X
        // client holding the selection) would freeze croft for as long as
        // xclip waits on it.
        if std::time::Instant::now() >= deadline {
            return None;
        }
        let ran = bounded(crate::proc::Keep::All { cap: PASTE_CAP }, deadline)
            .run(Command::new(argv[0]).args(&argv[1..]))
            .ok()?;
        ran.status.success().then(|| ran.stdout.text())
    }

    /// The most of a paste croft keeps: far past any clipboard, there only
    /// so a reader that never stops writing cannot fill croft's memory
    /// before the deadline.
    const PASTE_CAP: usize = 1 << 30;

    // Linux only: they read `/proc` to see what was killed.
    #[cfg(all(test, target_os = "linux"))]
    mod tests {
        fn soon() -> std::time::Instant {
            std::time::Instant::now() + std::time::Duration::from_secs(1)
        }

        /// Whether `pid` has exited (or is a zombie no one has reaped yet),
        /// polled for up to two seconds.
        fn gone_soon(pid: &str) -> bool {
            let stat = format!("/proc/{pid}/stat");
            let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                let state = std::fs::read_to_string(&stat)
                    .ok()
                    .and_then(|s| s.rsplit(") ").next().map(|t| t.starts_with('Z')));
                if state.unwrap_or(true) {
                    return true;
                }
                if std::time::Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }

        /// #1154: `write_via` and `read_via` copy/read cleanly on success,
        /// reject non-zero exits, unread input, and spent deadlines, and give
        /// up at the deadline on helpers that never read, answer, or exit.
        #[test]
        fn write_and_read_via_handle_success_failure_spent_deadline_and_hangs() {
            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("clip");
            let sink = format!("cat > '{}'", out.display());

            // Writer: happy path, non-zero exit, ignored input, spent deadline.
            assert!(super::write_via(&["sh", "-c", &sink], "copied", soon()));
            assert_eq!(std::fs::read_to_string(&out).unwrap(), "copied");
            assert!(!super::write_via(
                &["sh", "-c", "cat >/dev/null; exit 1"],
                "x",
                soon()
            ));
            let huge = "x".repeat(4 << 20);
            assert!(!super::write_via(&["sh", "-c", "exit 0"], &huge, soon()));
            std::fs::remove_file(&out).unwrap();
            assert!(!super::write_via(
                &["sh", "-c", &sink],
                "late",
                std::time::Instant::now()
            ));
            assert!(!out.exists(), "spent deadline must start nothing");

            // Reader: happy path and spent deadline.
            assert_eq!(
                super::read_via(&["sh", "-c", "printf foo"], soon()).as_deref(),
                Some("foo")
            );
            assert_eq!(
                super::read_via(&["sh", "-c", "printf foo"], std::time::Instant::now()),
                None
            );

            // Hung writers (never exits; never reads 1 MiB) are bounded.
            let write_started = std::time::Instant::now();
            assert!(!super::write_via(
                &["sh", "-c", "cat >/dev/null; sleep 30"],
                "hi",
                soon()
            ));
            let big = "x".repeat(1 << 20);
            assert!(!super::write_via(&["sh", "-c", "sleep 30"], &big, soon()));
            assert!(
                write_started.elapsed() < std::time::Duration::from_secs(10),
                "hung writers took {:?}",
                write_started.elapsed()
            );

            // Hung readers (never answers; closes stdout and stays alive) are bounded.
            let read_started = std::time::Instant::now();
            assert_eq!(super::read_via(&["sh", "-c", "sleep 30"], soon()), None);
            assert_eq!(
                super::read_via(&["sh", "-c", "exec 1>&-; sleep 30"], soon()),
                None
            );
            assert!(
                read_started.elapsed() < std::time::Duration::from_secs(10),
                "hung readers took {:?}",
                read_started.elapsed()
            );
        }

        /// Giving up on a hung writer or reader kills its process group so no
        /// child stays holding the pipe (preventing late SIGPIPE), whereas a
        /// writer that finishes cleanly keeps background selection servers alive.
        #[test]
        fn helper_process_group_kills_children_on_timeout_but_keeps_on_clean_exit() {
            let dir = tempfile::tempdir().unwrap();

            // Hung writer's child is killed on timeout.
            let w_pidfile = dir.path().join("writer.pid");
            let w_script = format!("sleep 30 <&0 & echo $! > '{}'; wait", w_pidfile.display());
            let big = "x".repeat(1 << 20);
            assert!(!super::write_via(&["sh", "-c", &w_script], &big, soon()));
            let w_pid = std::fs::read_to_string(&w_pidfile).unwrap();
            let w_pid = w_pid.trim();
            assert!(
                gone_soon(w_pid),
                "the writer's child {w_pid} outlived the give-up"
            );

            // Hung reader's child is killed on timeout.
            let r_pidfile = dir.path().join("reader.pid");
            let r_script = format!("sleep 30 & echo $! > '{}'; wait", r_pidfile.display());
            assert_eq!(super::read_via(&["sh", "-c", &r_script], soon()), None);
            let r_pid = std::fs::read_to_string(&r_pidfile).unwrap();
            let r_pid = r_pid.trim();
            assert!(
                gone_soon(r_pid),
                "the reader's child {r_pid} outlived the give-up"
            );

            // Clean-exit writer keeps its background selection server running.
            let k_pidfile = dir.path().join("kept.pid");
            let k_script = format!(
                "cat >/dev/null; sleep 30 </dev/null >/dev/null 2>&1 & echo $! > '{}'",
                k_pidfile.display()
            );
            assert!(super::write_via(&["sh", "-c", &k_script], "kept", soon()));
            let k_pid = std::fs::read_to_string(&k_pidfile).unwrap();
            let k_pid = k_pid.trim();
            assert!(!gone_soon(k_pid), "the selection server {k_pid} was killed");
            let _ = std::process::Command::new("kill").arg(k_pid).status();
        }
    }
}

#[cfg(target_os = "macos")]
fn write_pbcopy(text: &str) -> bool {
    // Bounded like the Linux helpers (#2771).
    helper::write_via(&["pbcopy"], text, fallback_deadline())
}

#[cfg(target_os = "macos")]
pub mod macos {
    use std::ffi::CStr;
    use std::os::raw::{c_char, c_void};

    type ObjcId = *mut c_void;
    type Sel = *mut c_void;

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> ObjcId;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
        fn objc_msgSend();
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    pub fn read_string_native() -> Option<String> {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let result = read_string_native_inner();
            objc_autoreleasePoolPop(pool);
            result
        }
    }

    unsafe fn read_string_native_inner() -> Option<String> {
        unsafe {
            let pasteboard_class = class(b"NSPasteboard\0")?;
            let pasteboard = msg_send_id(pasteboard_class, sel(b"generalPasteboard\0")?);
            if pasteboard.is_null() {
                return None;
            }

            for type_name in [
                b"public.utf8-plain-text\0".as_slice(),
                b"public.plain-text\0".as_slice(),
                b"public.text\0".as_slice(),
                b"NSStringPboardType\0".as_slice(),
            ] {
                if let Some(value) = pasteboard_string_for_type(pasteboard, type_name) {
                    return Some(value);
                }
            }

            None
        }
    }

    unsafe fn pasteboard_string_for_type(
        pasteboard: ObjcId,
        type_name: &'static [u8],
    ) -> Option<String> {
        unsafe {
            let string_class = class(b"NSString\0")?;
            let pasteboard_type = msg_send_id_ptr(
                string_class,
                sel(b"stringWithUTF8String:\0")?,
                type_name.as_ptr().cast(),
            );
            if pasteboard_type.is_null() {
                return None;
            }

            let value = msg_send_id_id(pasteboard, sel(b"stringForType:\0")?, pasteboard_type);
            if value.is_null() {
                return None;
            }
            let utf8 = msg_send_ptr(value, sel(b"UTF8String\0")?);
            if utf8.is_null() {
                return None;
            }

            Some(CStr::from_ptr(utf8).to_string_lossy().into_owned())
        }
    }

    unsafe fn class(name: &'static [u8]) -> Option<ObjcId> {
        let c = unsafe { objc_getClass(name.as_ptr().cast()) };
        (!c.is_null()).then_some(c)
    }

    unsafe fn sel(name: &'static [u8]) -> Option<Sel> {
        let s = unsafe { sel_registerName(name.as_ptr().cast()) };
        (!s.is_null()).then_some(s)
    }

    unsafe fn msg_send_id(receiver: ObjcId, selector: Sel) -> ObjcId {
        unsafe {
            let f: unsafe extern "C" fn(ObjcId, Sel) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const ());
            f(receiver, selector)
        }
    }

    unsafe fn msg_send_id_ptr(receiver: ObjcId, selector: Sel, arg: *const c_char) -> ObjcId {
        unsafe {
            let f: unsafe extern "C" fn(ObjcId, Sel, *const c_char) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const ());
            f(receiver, selector, arg)
        }
    }

    unsafe fn msg_send_id_id(receiver: ObjcId, selector: Sel, arg: ObjcId) -> ObjcId {
        unsafe {
            let f: unsafe extern "C" fn(ObjcId, Sel, ObjcId) -> ObjcId =
                std::mem::transmute(objc_msgSend as *const ());
            f(receiver, selector, arg)
        }
    }

    unsafe fn msg_send_ptr(receiver: ObjcId, selector: Sel) -> *const c_char {
        unsafe {
            let f: unsafe extern "C" fn(ObjcId, Sel) -> *const c_char =
                std::mem::transmute(objc_msgSend as *const ());
            f(receiver, selector)
        }
    }

    pub fn write_string_native(text: &str) -> bool {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            let ok = write_string_inner(text);
            objc_autoreleasePoolPop(pool);
            ok
        }
    }

    /// Wipe NSPasteboard's contents. Used by the test guard's drop path
    /// to wipe a leftover test sentinel when no prior clipboard text was
    /// snapshotted at acquire-time.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn clear_native() {
        unsafe {
            let pool = objc_autoreleasePoolPush();
            clear_inner();
            objc_autoreleasePoolPop(pool);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    unsafe fn clear_inner() {
        unsafe {
            let Some(pb_class) = class(b"NSPasteboard\0") else {
                return;
            };
            let Some(general_sel) = sel(b"generalPasteboard\0") else {
                return;
            };
            let pasteboard = msg_send_id(pb_class, general_sel);
            if pasteboard.is_null() {
                return;
            }
            let Some(clear_sel) = sel(b"clearContents\0") else {
                return;
            };
            let _ = msg_send_isize(pasteboard, clear_sel);
        }
    }

    unsafe fn write_string_inner(text: &str) -> bool {
        unsafe {
            let Some(pb_class) = class(b"NSPasteboard\0") else {
                return false;
            };
            let Some(general_sel) = sel(b"generalPasteboard\0") else {
                return false;
            };
            let pasteboard = msg_send_id(pb_class, general_sel);
            if pasteboard.is_null() {
                return false;
            }

            let Some(clear_sel) = sel(b"clearContents\0") else {
                return false;
            };
            let _ = msg_send_isize(pasteboard, clear_sel);

            let Some(nsstring_class) = class(b"NSString\0") else {
                return false;
            };
            let Some(utf8_sel) = sel(b"stringWithUTF8String:\0") else {
                return false;
            };

            let Ok(payload) = std::ffi::CString::new(text) else {
                return false;
            };
            let value = msg_send_id_ptr(nsstring_class, utf8_sel, payload.as_ptr());
            if value.is_null() {
                return false;
            }

            let Ok(type_cstr) = std::ffi::CString::new("public.utf8-plain-text") else {
                return false;
            };
            let type_nsstr = msg_send_id_ptr(nsstring_class, utf8_sel, type_cstr.as_ptr());
            if type_nsstr.is_null() {
                return false;
            }

            let Some(set_string_sel) = sel(b"setString:forType:\0") else {
                return false;
            };
            msg_send_bool_id_id(pasteboard, set_string_sel, value, type_nsstr)
        }
    }

    unsafe fn msg_send_isize(receiver: ObjcId, selector: Sel) -> isize {
        unsafe {
            let f: unsafe extern "C" fn(ObjcId, Sel) -> isize =
                std::mem::transmute(objc_msgSend as *const ());
            f(receiver, selector)
        }
    }

    unsafe fn msg_send_bool_id_id(
        receiver: ObjcId,
        selector: Sel,
        arg1: ObjcId,
        arg2: ObjcId,
    ) -> bool {
        unsafe {
            let f: unsafe extern "C" fn(ObjcId, Sel, ObjcId, ObjcId) -> u8 =
                std::mem::transmute(objc_msgSend as *const ());
            f(receiver, selector, arg1, arg2) != 0
        }
    }
}

/// Test-only support for keeping clipboard tests deterministic.
///
/// Under `cargo test` the binary's tests run on a shared thread pool. If
/// `write_string` always went to the real `NSPasteboard`, every test in
/// the crate that exercises a copy gesture (terminal copy, editor copy,
/// editor cut, kill-to-EOL, ring-yank, …) would stomp on the host
/// clipboard concurrently with the clipboard regression tests, and the
/// round-trip assertions would flake on whichever write landed last.
///
/// The chosen design: `write_string` and `read_string` route to a
/// per-thread mock by default during tests. Tests that need to prove the
/// real macOS pasteboard path (the FFI bridge in `mod macos`) opt in
/// explicitly via `lock_clipboard_for_test`, which:
///   * Acquires a process-global `Mutex` so only one test at a time
///     drives the real OS clipboard.
///   * Flips the per-thread `REAL_OPT_IN` cell to `true` so
///     `write_string` / `read_string` skip the mock for the duration
///     of the guard.
#[cfg(any(test, feature = "test-hooks"))]
pub mod test_clip {
    use std::cell::{Cell, RefCell};
    use std::sync::{Mutex, MutexGuard};

    pub static CLIP_LOCK: Mutex<()> = Mutex::new(());

    thread_local! {
        static REAL_OPT_IN: Cell<bool> = const { Cell::new(false) };
        static MOCK: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub fn real_clipboard_opt_in() -> bool {
        REAL_OPT_IN.with(|c| c.get())
    }

    pub fn mock_write(text: &str) -> bool {
        MOCK.with(|b| *b.borrow_mut() = Some(text.to_string()));
        true
    }

    pub fn mock_read() -> Option<String> {
        MOCK.with(|b| b.borrow().clone())
    }

    thread_local! {
        /// `super::LAST_COPY` in tests: per thread like the mock, so one
        /// test's copy is never another's paste.
        static LAST_COPY: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub fn remember_copy(text: &str) {
        LAST_COPY.with(|b| *b.borrow_mut() = Some(text.to_string()));
    }

    pub fn last_copy() -> Option<String> {
        LAST_COPY.with(|b| b.borrow().clone())
    }

    thread_local! {
        /// What `super::send_osc52` was asked to send on this thread.
        static OSC52_SENT: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub fn record_osc52(text: &str) {
        OSC52_SENT.with(|b| b.borrow_mut().push(text.to_string()));
    }

    /// The OSC 52 copies this thread sent since the last call, oldest first.
    pub fn take_osc52_sent() -> Vec<String> {
        OSC52_SENT.with(|b| std::mem::take(&mut *b.borrow_mut()))
    }

    /// Read the host clipboard through the platform-native backend, bypassing
    /// the opt-in routing. Used to snapshot the real clipboard before a
    /// real-clipboard test runs so it can be restored afterwards.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn native_read() -> Option<String> {
        #[cfg(target_os = "macos")]
        {
            super::macos::read_string_native()
        }
        #[cfg(target_os = "linux")]
        {
            super::linux::read_string()
        }
    }

    /// Restore the host clipboard to `prev` (or wipe it if there was nothing),
    /// through the platform-native backend.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn native_restore(prev: Option<String>) {
        match prev {
            Some(text) => {
                #[cfg(target_os = "macos")]
                {
                    let _ = super::macos::write_string_native(&text);
                }
                #[cfg(target_os = "linux")]
                {
                    let _ = super::linux::write_string(&text);
                }
            }
            None => {
                #[cfg(target_os = "macos")]
                {
                    super::macos::clear_native();
                }
                #[cfg(target_os = "linux")]
                {
                    // Linux has no "clear"; overwriting with empty is the
                    // closest equivalent and a no-op when no backend exists.
                    let _ = super::linux::write_string("");
                }
            }
        }
    }

    /// Guard returned by `lock_clipboard_for_test`. While held, the
    /// current thread's `write_string` / `read_string` calls bypass the
    /// per-thread mock and exercise the real OS clipboard, and no
    /// other test — in this process or any other — drives the clipboard
    /// concurrently.
    ///
    /// On macOS and Linux the guard also snapshots the system clipboard at
    /// acquire-time and restores it on drop, so a `cargo test` run never
    /// leaves a test sentinel (e.g. `croft-terminal-cmdc-<pid>`) sitting
    /// on the developer's real clipboard for the next paste to surface.
    /// (On a headless box with no clipboard backend the snapshot is `None`
    /// and restore is a harmless no-op.)
    pub struct ClipboardTestGuard {
        _mutex: MutexGuard<'static, ()>,
        /// Cross-process exclusion: a process-per-test runner
        /// (cargo-nextest) gives every test its own process, so
        /// `CLIP_LOCK` alone cannot keep two tests off the ONE system
        /// pasteboard. An exclusive advisory lock on a well-known file
        /// extends the exclusion across processes; the kernel releases
        /// it when the file closes on drop — including when a test
        /// process dies, so a killed test can never wedge the rest.
        ///
        /// The lock file lives under the checkout's own `target/`, not
        /// the shared temp dir: every test process of a run compiles
        /// from the same checkout (so they agree on the path), and a
        /// user-owned directory means no other local user can pre-plant
        /// a symlink at the predictable name and have `open` clobber
        /// its target.
        _file_lock: std::fs::File,
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        snapshot: Option<String>,
    }

    impl ClipboardTestGuard {
        pub fn acquire() -> Self {
            let mutex = CLIP_LOCK
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let lock_dir = std::env::temp_dir();
            std::fs::create_dir_all(&lock_dir).expect("clipboard test lock dir must exist");
            let file_lock = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(lock_dir.join("croft-clipboard-test.lock"))
                .expect("clipboard test lock file must open");
            loop {
                match file_lock.lock() {
                    Ok(()) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => panic!("clipboard test file lock failed: {e}"),
                }
            }
            // Snapshot only once BOTH locks are held: until then the
            // pasteboard may hold another test process's sentinel, and
            // restoring that on drop would hand it to the next paste.
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let snapshot = native_read();
            REAL_OPT_IN.with(|c| c.set(true));
            Self {
                _mutex: mutex,
                _file_lock: file_lock,
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                snapshot,
            }
        }
    }

    impl Drop for ClipboardTestGuard {
        fn drop(&mut self) {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            native_restore(self.snapshot.take());
            REAL_OPT_IN.with(|c| c.set(false));
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn lock_clipboard_for_test() -> test_clip::ClipboardTestGuard {
    test_clip::ClipboardTestGuard::acquire()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn lock_clipboard() -> test_clip::ClipboardTestGuard {
        lock_clipboard_for_test()
    }

    fn unique_sentinel(label: &str) -> String {
        format!(
            "croft-clip-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        )
    }

    /// `write_string` / `read_string` and the direct NSPasteboard FFI bridge
    /// round-trip plain, overwritten, UTF-8/emoji/CJK, and multi-line payloads.
    #[test]
    fn nspasteboard_round_trips_plain_overwrite_unicode_multiline_and_native() {
        let _g = lock_clipboard();
        let payloads = [
            ("plain", unique_sentinel("plain")),
            ("overwrite-first", unique_sentinel("first")),
            ("overwrite-second", unique_sentinel("second")),
            (
                "unicode",
                format!("héllo · 世界 · 🦀 · {}", unique_sentinel("unicode")),
            ),
            (
                "multiline",
                format!("first\nsecond\nthird-{}", unique_sentinel("multiline")),
            ),
        ];
        for (label, sentinel) in &payloads {
            assert!(
                write_string(sentinel),
                "write_string must succeed on macOS via NSPasteboard ({label})"
            );
            assert_eq!(
                read_string().as_deref(),
                Some(sentinel.as_str()),
                "NSPasteboard round-trip must preserve {label} payloads verbatim"
            );
        }

        let native = unique_sentinel("native-direct");
        assert!(
            macos::write_string_native(&native),
            "the NSPasteboard FFI bridge itself must succeed on macOS"
        );
        assert_eq!(read_string().as_deref(), Some(native.as_str()));
    }

    /// Payloads containing an embedded NUL byte return `false` without
    /// panicking or clobbering prior clipboard contents.
    #[test]
    fn write_string_rejects_payloads_containing_a_nul_byte_without_panicking() {
        let _g = lock_clipboard();
        let baseline = unique_sentinel("baseline");
        assert!(write_string(&baseline));
        let with_nul = "before\0after";
        assert!(
            !write_string(with_nul),
            "embedded nul byte must surface as a clean false from write_string instead of panicking inside the FFI bridge"
        );
        assert_eq!(
            read_string().as_deref(),
            Some(baseline.as_str()),
            "a failed write must not clobber the previous clipboard contents"
        );
    }
}

/// Linux-backend parity for the clipboard round-trip the macOS tests above
/// cover via NSPasteboard. Exercises the real `wl-copy`/`xclip`/`xsel` path
/// through `write_string`/`read_string` (the test guard snapshots and restores
/// the developer's clipboard, so no sentinel leaks). On a headless box with
/// none of those tools installed, `write_string` returns `false` and the test
/// skips cleanly rather than failing — the same graceful degradation the
/// production OSC-52 fallback relies on.
#[cfg(all(test, target_os = "linux"))]
mod linux_backend_tests {
    use super::*;

    #[test]
    fn write_then_read_round_trips_when_a_clipboard_backend_is_available() {
        let _g = lock_clipboard_for_test();
        let sentinel = format!(
            "croft-linux-clip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        if !write_string(&sentinel) {
            // No wl-copy/xclip/xsel on this box (headless CI/SSH): nothing to
            // assert against. Treat as skipped, not failed.
            eprintln!(
                "linux_backend_tests: no clipboard backend (wl-copy/xclip/xsel) available — skipping"
            );
            return;
        }
        assert_eq!(
            read_string().as_deref(),
            Some(sentinel.as_str()),
            "a Linux clipboard backend must return exactly what write_string just put on it"
        );
    }
}

/// Parity for platforms with no integrated clipboard backend (e.g. Android,
/// where the freedesktop tools don't exist): `write_string`/`read_string` must
/// fail soft — `false` / `None`, never a panic — so the caller's OSC-52
/// fallback can take over. Mirrors the macOS and Linux coverage above for the
/// "no native backend" arm of the cfg cascade.
#[cfg(all(test, not(any(target_os = "macos", target_os = "linux"))))]
mod other_os_backend_tests {
    use super::*;

    #[test]
    fn clipboard_is_a_graceful_no_op_without_a_native_backend() {
        let _g = lock_clipboard_for_test();
        assert!(
            !write_string("croft-no-backend-probe"),
            "without a native backend, write_string must report false so the caller falls back to OSC 52"
        );
        assert_eq!(
            read_string(),
            None,
            "without a native backend, read_string must yield None rather than panic"
        );
    }
}

/// The OSC 52 sequence, on every platform; the backends' tests above are
/// each for one platform.
#[cfg(test)]
mod osc52_tests {
    use super::*;

    /// `osc52_copy_seq` wraps ASCII, empty, and UTF-8 payloads in the
    /// `\x1b]52;c;<base64>\x07` envelope.
    #[test]
    fn osc52_copy_seq_encodes_ascii_empty_and_unicode() {
        assert_eq!(osc52_copy_seq("hello"), b"\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(osc52_copy_seq(""), b"\x1b]52;c;\x07");

        let bytes = osc52_copy_seq("héllo");
        assert!(bytes.starts_with(b"\x1b]52;c;"));
        assert_eq!(*bytes.last().unwrap(), 0x07);
        use base64::Engine;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&bytes[7..bytes.len() - 1])
            .unwrap();
        assert_eq!(decoded, "héllo".as_bytes());
    }
}
