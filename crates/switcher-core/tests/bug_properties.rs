//! Property tests turning every fixed `switcher-core` bug (BUG-01..BUG-08) into a
//! randomized behavioral invariant.
use proptest::prelude::*;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Barrier;
use std::thread;
use switcher_core::launch::resolve_target;
use switcher_core::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "switcher-core-prop-{}-{}-{tag}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .unwrap();
        Self(root)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cfg(cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

fn slug() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_-]{1,14}"
}

fn any_provider() -> impl Strategy<Value = Provider> {
    prop::sample::select(Provider::ALL.to_vec())
}

fn auto_switch_provider() -> impl Strategy<Value = Provider> {
    prop::sample::select(vec![
        Provider::Claude,
        Provider::Codex,
        Provider::Grok,
        Provider::OpenCode,
        Provider::Gemini,
        Provider::Copilot,
    ])
}

fn make_account(id: &str) -> AccountRecord {
    let mut rec = AccountRecord::new(AccountId::new(id).unwrap());
    rec.email = format!("{id}@example.invalid");
    rec.has_binding = true;
    rec.native_account_id = Some(format!("native-{id}"));
    rec
}

// BUG-01: Architecture-specific O_NOFOLLOW must reject symlinked lock and DB files on Linux.
proptest! {
    #![proptest_config(cfg(24))]

    #[test]
    fn prop_bug01_o_nofollow_rejects_symlinks(
        name in slug(),
        payload in prop::collection::vec(any::<u8>(), 1..=128),
    ) {
        let dir = TempDir::new("bug01");
        let real_lock = dir.0.join(format!("{name}.real.lock"));
        let link_lock = dir.0.join(format!("{name}.link.lock"));
        fs::write(&real_lock, &payload).unwrap();
        symlink(&real_lock, &link_lock).unwrap();

        prop_assert!(FileLock::try_lock_exclusive_file(&link_lock).is_err());
        prop_assert!(FileLock::lock_exclusive_file(&link_lock).is_err());
        prop_assert_eq!(fs::read(&real_lock).unwrap(), payload.clone());

        // Control: regular non-symlink lock path succeeds.
        let ok_lock = dir.0.join(format!("{name}.ok.lock"));
        let _guard = FileLock::try_lock_exclusive_file(&ok_lock).unwrap();

        // Symlinked DB lock file must also reject StateStore::open without clobbering target.
        let db_path = dir.0.join(format!("{name}.db"));
        let db_lock = db_path.with_added_extension("lock");
        let lock_target = dir.0.join(format!("{name}.db.target"));
        fs::write(&lock_target, &payload).unwrap();
        symlink(&lock_target, &db_lock).unwrap();
        prop_assert!(StateStore::open(&db_path).is_err());
        prop_assert_eq!(fs::read(&lock_target).unwrap(), payload);
    }
}

// BUG-02: commit_auto_switch must record cooldown on the departing account, never the incoming one.
proptest! {
    #![proptest_config(cfg(24))]

    #[test]
    fn prop_bug02_auto_switch_cooldown_on_departing_account(
        provider in auto_switch_provider(),
        from_slug in slug(),
        to_slug in slug(),
        now in 1_000i64..2_000_000_000i64,
        cooldown_secs in 1i64..86_400i64,
    ) {
        let from_id = format!("from-{from_slug}");
        let to_id = format!("to-{to_slug}");
        let dir = TempDir::new("bug02");
        let mut store = StateStore::open(dir.0.join("state.db")).unwrap();
        store.upsert_account(provider, &make_account(&from_id), Some("profile:/tmp/a")).unwrap();
        store.upsert_account(provider, &make_account(&to_id), Some("profile:/tmp/b")).unwrap();

        let from = AccountId::new(&from_id).unwrap();
        let to = AccountId::new(&to_id).unwrap();
        let rev = store.load_provider_state(provider).unwrap().revision;
        let rev = store.commit_selection(provider, rev, &from, true, None).unwrap();

        let until = Timestamp(now + cooldown_secs);
        store.commit_auto_switch(provider, rev, &to, until).unwrap();

        let state = store.load_provider_state(provider).unwrap();
        prop_assert_eq!(state.active.as_ref(), Some(&to));
        prop_assert!(state.hand_picked.is_none());
        prop_assert_eq!(state.account(&from).unwrap().auto_switch_cooldown_until, Some(until));
        prop_assert_eq!(state.account(&to).unwrap().auto_switch_cooldown_until, None);
    }
}

// BUG-03: FileLock::drop must explicitly unlock flock before closing fd so a forked child
// inheriting the open file description cannot retain the lock after Drop.
proptest! {
    #![proptest_config(cfg(12))]

    #[test]
    fn prop_bug03_file_lock_explicit_unlock_across_inherited_fd(name in slug()) {
        let dir = TempDir::new("bug03");
        let lock_path = dir.0.join(format!("{name}.lock"));

        let mut pipe_fds = [0i32; 2];
        // SAFETY: pipe_fds is a valid 2-int buffer for POSIX pipe(2).
        let rc = unsafe { libc::pipe(pipe_fds.as_mut_ptr()) };
        prop_assert_eq!(rc, 0);

        let guard = FileLock::try_lock_exclusive_file(&lock_path).unwrap();
        prop_assert!(FileLock::try_lock_exclusive_file(&lock_path).is_err());

        // SAFETY: child immediately blocks on raw read(2) and exits via _exit(0) without
        // touching any Rust allocator or mutex, preserving POSIX async-signal safety.
        let pid = unsafe { libc::fork() };
        prop_assert!(pid >= 0);
        if pid == 0 {
            // SAFETY: raw POSIX close/read/_exit syscalls on inherited pipe fds are async-signal-safe.
            unsafe {
                libc::close(pipe_fds[1]);
                let mut byte = 0u8;
                let _ = libc::read(pipe_fds[0], (&mut byte as *mut u8).cast(), 1);
                libc::_exit(0);
            }
        }
        // SAFETY: parent closes read end of pipe.
        unsafe { libc::close(pipe_fds[0]) };

        // Drop the FileLock while the forked child still holds the inherited open file description.
        drop(guard);
        let reacquired = FileLock::try_lock_exclusive_file(&lock_path);

        // Release and reap the child before asserting so we never leak a child process on failure.
        // SAFETY: closing write end unblocks child's read; waitpid reaps pid.
        unsafe {
            libc::close(pipe_fds[1]);
            let mut status = 0i32;
            let _ = libc::waitpid(pid, &mut status, 0);
        }

        prop_assert!(
            reacquired.is_ok(),
            "FileLock remained held by forked child's inherited fd after Drop"
        );
    }
}

// BUG-04: StagedFile::write must enforce exact requested permissions even under UMask=0077.
#[test]
fn prop_bug04_staged_file_mode_immune_to_umask() {
    if std::env::var_os("SWITCHER_PROP_UMASK_ISOLATED").is_none() {
        let out = Command::new("/bin/sh")
            .args(["-c", "umask 077 && exec \"$1\" --exact prop_bug04_staged_file_mode_immune_to_umask --nocapture", "sh"])
            .arg(std::env::current_exe().unwrap())
            .env("SWITCHER_PROP_UMASK_ISOLATED", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "isolated umask property test failed:\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let mut runner = proptest::test_runner::TestRunner::new(cfg(24));
    let strategy = (
        slug(),
        prop::collection::vec(any::<u8>(), 0..=2048),
        prop::sample::select(vec![0o600u32, 0o640, 0o644, 0o700, 0o750, 0o755]),
    );
    runner
        .run(&strategy, |(name, bytes, mode)| {
            let dir = TempDir::new("bug04");
            let dst = dir.0.join(&name);
            StagedFile::write(&dir.0, &bytes, mode)
                .unwrap()
                .replace(&dst)
                .unwrap();
            let actual_mode = fs::metadata(&dst).unwrap().permissions().mode() & 0o777;
            prop_assert_eq!(actual_mode, mode);
            prop_assert_eq!(fs::read(&dst).unwrap(), bytes);
            Ok(())
        })
        .unwrap();
}

// BUG-05: Core selection SQL must reject needs_relogin, inactive, or unbound accounts.
proptest! {
    #![proptest_config(cfg(32))]

    #[test]
    fn prop_bug05_selection_rejects_needs_relogin_and_ineligible_accounts(
        provider in any_provider(),
        cand_slug in slug(),
        inactive in any::<bool>(),
        has_binding in any::<bool>(),
        needs_relogin in any::<bool>(),
    ) {
        let dir = TempDir::new("bug05");
        let mut store = StateStore::open(dir.0.join("state.db")).unwrap();
        let healthy = AccountId::new("healthy").unwrap();
        store.upsert_account(provider, &make_account("healthy"), Some("profile:/tmp/h")).unwrap();
        let rev = store.load_provider_state(provider).unwrap().revision;
        let rev = store.commit_selection(provider, rev, &healthy, true, None).unwrap();

        let cand_id = AccountId::new(format!("cand-{cand_slug}")).unwrap();
        let mut rec = AccountRecord::new(cand_id.clone());
        rec.email = "cand@example.invalid".into();
        rec.inactive = inactive;
        rec.has_binding = has_binding;
        rec.health.needs_relogin = needs_relogin;
        let binding = has_binding.then_some("profile:/tmp/c");
        store.upsert_account(provider, &rec, binding).unwrap();

        let before = store.load_provider_state(provider).unwrap();
        let eligible = !inactive && has_binding && !needs_relogin;
        let result = store.commit_selection(provider, before.revision, &cand_id, true, None);
        if eligible {
            prop_assert!(result.is_ok());
            prop_assert_eq!(store.load_provider_state(provider).unwrap().active, Some(cand_id));
        } else {
            prop_assert!(matches!(result, Err(StateError::NotFound)));
            prop_assert_eq!(store.load_provider_state(provider).unwrap(), before);
            prop_assert_eq!(store.load_provider_state(provider).unwrap().active, Some(healthy));
        }
        let _ = rev;
    }
}

// BUG-06: SnapshotReader::read_launch_snapshot must read routing flags and selection atomically.
proptest! {
    #![proptest_config(cfg(8))]

    #[test]
    fn prop_bug06_launch_snapshot_reads_flags_atomically(flips in 40usize..=80) {
        let dir = TempDir::new("bug06");
        let db = dir.0.join("state.db");
        let mut writer = StateStore::open(&db).unwrap();
        let a = AccountId::new("a").unwrap();
        writer
            .upsert_account(Provider::Antigravity, &make_account("a"), Some("profile:/tmp/a"))
            .unwrap();
        let rev = writer.load_provider_state(Provider::Antigravity).unwrap().revision;
        writer
            .commit_selection(Provider::Antigravity, rev, &a, true, None)
            .unwrap();
        writer
            .set_settings(&[
                ("handed_back", "false".into()),
                ("codex.managed", "true".into()),
                ("agy.mode", "local".into()),
            ])
            .unwrap();

        let barrier = Barrier::new(3);
        let done = AtomicBool::new(false);
        let saw_state_a = AtomicBool::new(false);
        let saw_state_b = AtomicBool::new(false);

        thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let mut reader = SnapshotReader::open(&db).unwrap();
                    barrier.wait();
                    loop {
                        let snap = reader.read_launch_snapshot(Provider::Antigravity).unwrap();
                        assert_eq!(snap.selection.active.as_ref(), Some(&a));
                        assert_eq!(snap.selection.binding_ref.as_deref(), Some("profile:/tmp/a"));
                        let state_a = !snap.handed_back
                            && snap.codex_managed
                            && snap.agy_mode == AntigravityMode::Local;
                        let state_b = snap.handed_back
                            && !snap.codex_managed
                            && snap.agy_mode == AntigravityMode::Multi;
                        assert!(
                            state_a || state_b,
                            "torn launch snapshot: handed_back={} codex_managed={} agy_mode={:?}",
                            snap.handed_back,
                            snap.codex_managed,
                            snap.agy_mode
                        );
                        if state_a {
                            saw_state_a.store(true, Ordering::Release);
                        }
                        if state_b {
                            saw_state_b.store(true, Ordering::Release);
                        }
                        if done.load(Ordering::Acquire) {
                            break;
                        }
                    }
                });
            }
            struct DoneGuard<'a>(&'a AtomicBool);
            impl Drop for DoneGuard<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let _guard = DoneGuard(&done);
            barrier.wait();
            for i in 0..flips {
                let pair = if i.is_multiple_of(2) {
                    [
                        ("handed_back", "true".into()),
                        ("codex.managed", "false".into()),
                        ("agy.mode", "multi".into()),
                    ]
                } else {
                    [
                        ("handed_back", "false".into()),
                        ("codex.managed", "true".into()),
                        ("agy.mode", "local".into()),
                    ]
                };
                writer.set_settings(&pair).unwrap();
                if i < 4 {
                    thread::yield_now();
                }
            }
            // Ensure readers observe both committed states before ending.
            let mut extra = 0usize;
            while !(saw_state_a.load(Ordering::Acquire) && saw_state_b.load(Ordering::Acquire))
                && extra < 200
            {
                let pair = if extra.is_multiple_of(2) {
                    [
                        ("handed_back", "true".into()),
                        ("codex.managed", "false".into()),
                        ("agy.mode", "multi".into()),
                    ]
                } else {
                    [
                        ("handed_back", "false".into()),
                        ("codex.managed", "true".into()),
                        ("agy.mode", "local".into()),
                    ]
                };
                writer.set_settings(&pair).unwrap();
                thread::sleep(std::time::Duration::from_millis(1));
                extra += 1;
            }
        });
        prop_assert!(
            saw_state_a.load(Ordering::Acquire) && saw_state_b.load(Ordering::Acquire),
            "readers did not observe both committed states"
        );
    }
}

// BUG-07: Opening an existing v1 database must reconcile any missing providers or default settings
// without clobbering existing custom settings or surviving account records.
proptest! {
    #![proptest_config(cfg(24))]

    #[test]
    fn prop_bug07_v1_reopen_reconciles_missing_registry_rows(
        drop_providers in prop::sample::subsequence(Provider::ALL.to_vec(), 1..=7),
        drop_settings in prop::sample::subsequence(
            vec![
                "merge_accounts",
                "compact_accounts",
                "menu_usage_bars",
                "antigravity_other_models",
                "reset_notifications",
                "auto_use_reset",
                "auto_switch_claude",
            ],
            1..=7,
        ),
        custom_val in slug(),
    ) {
        let dir = TempDir::new("bug07");
        let db_path = dir.0.join("state.db");
        {
            let mut store = StateStore::open(&db_path).unwrap();
            store.set_setting("custom.key", &custom_val).unwrap();
            store.set_setting("merge_accounts", "true").unwrap();
        }
        {
            let conn = switcher_core::sqlite::Connection::open(&db_path, false).unwrap();
            for p in &drop_providers {
                conn.execute(
                    "DELETE FROM providers WHERE provider=?",
                    &[Some(p.as_str().to_owned())],
                )
                .unwrap();
            }
            for s in &drop_settings {
                conn.execute("DELETE FROM settings WHERE key=?", &[Some((*s).to_owned())])
                    .unwrap();
            }
        }
        let store = StateStore::open(&db_path).unwrap();
        let providers: BTreeSet<&'static str> = store
            .providers()
            .unwrap()
            .into_iter()
            .map(|(p, _, _)| p.as_str())
            .collect();
        let expected_providers: BTreeSet<&'static str> = [
            "claude",
            "codex",
            "antigravity",
            "grok",
            "opencode",
            "gemini",
            "copilot",
        ]
        .into_iter()
        .collect();
        prop_assert_eq!(providers, expected_providers);

        let settings = store.get_settings().unwrap();
        prop_assert_eq!(settings.get("custom.key").map(String::as_str), Some(custom_val.as_str()));
        for s in &drop_settings {
            prop_assert_eq!(settings.get(*s).map(String::as_str), Some("false"));
        }
        if !drop_settings.contains(&"merge_accounts") {
            prop_assert_eq!(settings.get("merge_accounts").map(String::as_str), Some("true"));
        }
    }
}

// BUG-08: resolve_target must reject shebang and /usr/bin/env self-references, search
// antigravity/agy aliases, prefer NotFile/NotExecutable over SelfReference, and preserve
// fallback resolution when PATH is unset.
proptest! {
    #![proptest_config(cfg(24))]

    #[test]
    fn prop_bug08_resolve_target_shebang_alias_and_error_precedence(
        provider_shim in prop::sample::select(vec!["codex", "claude", "grok", "gemini", "copilot", "opencode"]),
        use_env_shebang in any::<bool>(),
        self_first in any::<bool>(),
        unusable_is_dir in any::<bool>(),
        agy_primary in any::<bool>(),
    ) {
        let dir = TempDir::new("bug08");
        let self_exe = fs::canonicalize("/proc/self/exe").unwrap();

        // (a) Wrapper script whose shebang points to our own executable (directly or via /usr/bin/env).
        let self_dir = dir.0.join("self_dir");
        let bad_dir = dir.0.join("bad_dir");
        let good_dir = dir.0.join("good_dir");
        for d in [&self_dir, &bad_dir, &good_dir] {
            fs::create_dir(d).unwrap();
        }
        let shim_link = self_dir.join(provider_shim);
        symlink(&self_exe, &shim_link).unwrap();

        let wrapper_dir = dir.0.join("wrapper_dir");
        fs::create_dir(&wrapper_dir).unwrap();
        let wrapper = wrapper_dir.join(provider_shim);
        let shebang = if use_env_shebang {
            format!("#!/usr/bin/env {provider_shim}\n")
        } else {
            format!("#!{}\n", shim_link.display())
        };
        fs::write(&wrapper, shebang).unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();

        // With shim ahead of wrapper on PATH, resolve_target must reject the shebang self-reference.
        let loop_path = std::env::join_paths([&self_dir, &wrapper_dir]).unwrap();
        let loop_err = resolve_target(OsStr::new(provider_shim), None, Some(&loop_path)).unwrap_err();
        prop_assert!(loop_err.contains("resolves to the shim"), "err={loop_err}");

        // With a real executable target after the wrapper, resolve_target must skip the wrapper
        // and resolve the real target.
        let real_bin = good_dir.join(provider_shim);
        fs::write(&real_bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&real_bin, fs::Permissions::from_mode(0o700)).unwrap();
        let ok_path = std::env::join_paths([&self_dir, &wrapper_dir, &good_dir]).unwrap();
        prop_assert_eq!(
            resolve_target(OsStr::new(provider_shim), None, Some(&ok_path)).unwrap(),
            real_bin
        );

        // (b) Error precedence: unusable (directory or non-executable) must never be shadowed by SelfReference.
        let unusable = bad_dir.join(provider_shim);
        if unusable_is_dir {
            fs::create_dir(&unusable).unwrap();
        } else {
            fs::write(&unusable, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&unusable, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let prec_dirs: [&Path; 2] = if self_first {
            [&self_dir, &bad_dir]
        } else {
            [&bad_dir, &self_dir]
        };
        let prec_path = std::env::join_paths(prec_dirs).unwrap();
        let prec_err = resolve_target(OsStr::new(provider_shim), None, Some(&prec_path)).unwrap_err();
        let expected_reason = if unusable_is_dir {
            "not a regular file"
        } else {
            "not executable"
        };
        prop_assert!(
            prec_err.contains(expected_reason),
            "expected {expected_reason} to beat SelfReference, got: {prec_err}"
        );

        // (c) Antigravity alias fallback: invoking agy finds antigravity and vice versa.
        let alias_dir = dir.0.join("alias_dir");
        fs::create_dir(&alias_dir).unwrap();
        let (invoked, installed) = if agy_primary {
            ("agy", "antigravity")
        } else {
            ("antigravity", "agy")
        };
        let alias_bin = alias_dir.join(installed);
        fs::write(&alias_bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&alias_bin, fs::Permissions::from_mode(0o700)).unwrap();
        let alias_path = std::env::join_paths([&alias_dir]).unwrap();
        prop_assert_eq!(
            resolve_target(OsStr::new(invoked), None, Some(&alias_path)).unwrap(),
            alias_bin
        );
    }
}
