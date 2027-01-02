// Fast path for the installed Linux provider links. Rust owns diagnostics,
// SQLite and every case that cannot be decided from a verified v1 cache.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/auxvec.h>
#include <linux/limits.h>
#include <linux/stat.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

// No CRT. Pass the untouched kernel stack to C with normal ABI alignment.
#if defined(__x86_64__)
__asm__(".global _start\n_start:\nmov %rsp,%rdi\ncall shim_start");
static inline long call(long nr, long a, long b, long c, long d, long e) {
    register long r10 __asm__("r10") = d;
    register long r8 __asm__("r8") = e;
    __asm__ volatile ("syscall" : "+a"(nr)
                      : "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8)
                      : "rcx", "r11", "memory", "cc");
    return nr;
}
#elif defined(__aarch64__)
__asm__(".global _start\n_start:\nmov x0,sp\nbl shim_start");
static inline long call(long nr, long a, long b, long c, long d, long e) {
    register long x8 __asm__("x8") = nr;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    register long x3 __asm__("x3") = d;
    register long x4 __asm__("x4") = e;
    __asm__ volatile ("svc 0" : "+r"(x0)
                      : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4)
                      : "memory", "cc");
    return x0;
}
#else
#error "switcher-shim requires x86_64 or aarch64 Linux"
#endif

static long metadata(int fd, const char *path, int flags, struct statx *st) {
    return call(SYS_statx, fd, (long)path, flags, STATX_BASIC_STATS, (long)st);
}

static long open_read(const char *path, int flags) {
    return call(SYS_openat, AT_FDCWD, (long)path, O_RDONLY | O_CLOEXEC | flags, 0, 0);
}

static void close_fd(int fd) {
    call(SYS_close, fd, 0, 0, 0, 0);
}

static long read_link(const char *path, char *buf) {
    long n = call(SYS_readlinkat, AT_FDCWD, (long)path, (long)buf, PATH_MAX, 0);
    if (n <= 0 || n >= PATH_MAX) return -1;
    buf[n] = 0;
    return n;
}

static void execute(const char *path, char **args, char **envp) {
    call(SYS_execve, (long)path, (long)args, (long)envp, 0, 0);
}

static size_t length(const char *s) {
    size_t n = 0;
    while (s[n]) ++n;
    return n;
}

static bool equal(const char *a, const char *b) {
    while (*a && *a == *b) { ++a; ++b; }
    return *a == *b;
}

static bool same_bytes(const void *a, const void *b, size_t n) {
    const unsigned char *x = a, *y = b;
    for (size_t i = 0; i < n; ++i)
        if (x[i] != y[i]) return false;
    return true;
}

static size_t copy(char *out, const char *s, size_t n) {
    for (size_t i = 0; i < n; ++i) out[i] = s[i];
    out[n] = 0;
    return n;
}

// Length of the parent including its trailing slash, or zero if none.
static size_t parent(const char *path, size_t n) {
    while (n && path[n-1] != '/') --n;
    return n;
}

static bool switcher_path(char *out, bool adjacent) {
    const char *suffix = adjacent ? "switcher" : "bin/switcher";
    long n = read_link("/proc/self/exe", out);
    if (n < 0 || out[0] != '/') return false;
    size_t dir = parent(out, n);
    if (!adjacent) {
        if (dir) dir = parent(out, dir - 1);
        if (dir) dir = parent(out, dir - 1);
    }
    if (!dir || dir + length(suffix) >= PATH_MAX) return false;
    copy(out + dir, suffix, length(suffix));
    return true;
}

// The original argument and environment vectors are never modified, even
// when execve fails after the complete replacement environment was built.
static char **argv, **orig_envp;

static _Noreturn void fallback_switcher(char **args, char **envp) {
    char path[PATH_MAX];
    if (switcher_path(path, false)) execute(path, args, envp);
    if (switcher_path(path, true)) execute(path, args, envp);
    static const char error[] = "switcher: cannot exec fallback\n";
    call(SYS_write, 2, (long)error, sizeof(error) - 1, 0, 0);
    call(SYS_exit_group, 126, 0, 0, 0, 0);
    __builtin_unreachable();
}

static _Noreturn void fallback(void) {
    fallback_switcher(argv, orig_envp);
}

static size_t append(char *out, size_t n, const char *s) {
    size_t len = length(s);
    if (n + len >= PATH_MAX) fallback();
    return n + copy(out + n, s, len);
}

static size_t join(char *out, size_t n, const char *s) {
    if (n && out[n-1] != '/') n = append(out, n, "/");
    return append(out, n, s);
}

// Match an exact key, also used for --option and --option=value.
static const char *after_key(const char *s, const char *key) {
    while (*key && *key == *s) { ++key; ++s; }
    return !*key && (*s == '=' || !*s) ? s : NULL;
}

static const char *env(const char *key) {
    for (char **p = orig_envp; *p; ++p) {
        const char *end = after_key(*p, key);
        if (end && *end == '=') return end + 1;
    }
    return NULL;
}

// Order, provider IDs and auth overrides mirror switcher-core/domain.rs.
enum provider { CLAUDE, CODEX, AGY, GROK, OPENCODE, GEMINI, COPILOT, COUNT };
static const struct {
    const char *id, *home_key, *strip[7];
} providers[COUNT] = {
    [CLAUDE]   = {"claude", "CLAUDE_CONFIG_DIR",
                  {"ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN",
                   "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR"}},
    [CODEX]    = {"codex", "CODEX_HOME", {"OPENAI_API_KEY", "CODEX_API_KEY"}},
    [AGY]      = {"antigravity", "HOME", {NULL}},
    [GROK]     = {"grok", "GROK_HOME", {"GROK_API_KEY", "XAI_API_KEY"}},
    [OPENCODE] = {"opencode", NULL,
                  {"OPENCODE_AUTH_CONTENT", "OPENCODE_GO_API_KEY", "OPENCODE_CONFIG",
                   "OPENCODE_CONFIG_DIR", "OPENCODE_CONFIG_CONTENT", "OPENCODE_TEST_HOME"}},
    [GEMINI]   = {"gemini", "GEMINI_CLI_HOME",
                  {"GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_APPLICATION_CREDENTIALS"}},
    [COPILOT]  = {"copilot", "COPILOT_HOME", {"COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"}},
};

static uint64_t device(const struct statx *st) {
    uint32_t maj = st->stx_dev_major, min = st->stx_dev_minor;
    return ((uint64_t)(maj & 0xfffff000u) << 32) | ((uint64_t)(maj & 0xfffu) << 8)
         | ((uint64_t)(min & 0xffffff00u) << 12) | (min & 0xffu);
}

struct identity { uint64_t dev, ino; };
static struct identity self, control;

static struct identity identity(const struct statx *st) {
    return (struct identity){device(st), st->stx_ino};
}

static bool launcher(const struct statx *st) {
    struct identity file = identity(st);
    return (file.dev == self.dev && file.ino == self.ino)
        || (file.dev == control.dev && file.ino == control.ino);
}

// A target search skips the shim. An env interpreter search must stop at
// the first executable, even if it is the shim, to detect the loop.
static bool executable(const char *path, struct statx *st, bool interpreter) {
    long rc = metadata(AT_FDCWD, path, 0, st);
    if (rc == -ENOENT) return false;
    if (rc) fallback();
    if ((!interpreter && launcher(st)) || !S_ISREG(st->stx_mode)) return false;
    rc = call(SYS_faccessat2, AT_FDCWD, (long)path, X_OK, AT_EACCESS, 0);
    if (rc == -ENOSYS) fallback();
    return rc == 0;
}

// Leave path::absolute normalization and unusual PATH entries to Rust.
static const char *search_path(void) {
    const char *path = env("PATH");
    if (!path) return "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
    for (const char *p = path;; ++p) {
        if (*p != '/') fallback();
        const char *start = p;
        while (*p && *p != ':') {
            if (*p == '/') {
                if (p[1] == '/') fallback();
                if (p[1] == '.'
                    && (!p[2] || p[2] == ':' || p[2] == '/'
                        || (p[2] == '.' && (!p[3] || p[3] == ':' || p[3] == '/'))))
                    fallback();
            }
            ++p;
        }
        if (p - start > 1 && p[-1] == '/') fallback();
        if (!*p) return path;
    }
}

static const char *candidate(char *out, const char *dir, const char *name) {
    size_t n = 0;
    while (dir[n] && dir[n] != ':') ++n;
    if (n >= PATH_MAX) fallback();
    join(out, copy(out, dir, n), name);
    return dir[n] ? dir + n + 1 : NULL;
}

static bool space(char c) {
    return c == ' ' || c == '\t';
}

// As in launch.rs, env resolves its single command to the first executable,
// including a shim. Do not recursively interpret another script.
static bool script_loops(const char *path) {
    char buf[257];
    int fd = open_read(path, O_NONBLOCK);
    if (fd < 0) fallback();
    size_t n = 0;
    while (n < 256) {
        long got = call(SYS_read, fd, (long)(buf + n), 256 - n, 0, 0);
        if (got < 0) fallback();
        if (!got) break;
        n += got;
    }
    close_fd(fd);
    if (n < 2 || buf[0] != '#' || buf[1] != '!') return false;
    size_t end = 2;
    while (end < n && buf[end] != '\n') {
        if (!buf[end]) fallback();
        ++end;
    }
    if (end == 256) fallback();
    while (end > 2 && space(buf[end-1])) --end;
    buf[end] = 0;
    char *interp = buf + 2;
    while (space(*interp)) ++interp;
    char *arg = interp;
    while (*arg && !space(*arg)) ++arg;
    if (*arg) *arg++ = 0;
    struct statx st;
    if (!*interp || metadata(AT_FDCWD, interp, 0, &st)) fallback();
    if (launcher(&st)) return true;
    if (!equal(interp, "/usr/bin/env") && !equal(interp, "/bin/env")) return false;
    while (space(*arg)) ++arg;
    if (!*arg || *arg == '-') fallback();
    bool slash = false;
    for (char *p = arg; *p; ++p) {
        if (space(*p) || *p == '=') fallback();
        if (*p == '/') slash = true;
    }
    if (slash) {
        if (!executable(arg, &st, true)) fallback();
        return launcher(&st);
    }
    char file[PATH_MAX];
    for (const char *dir = search_path(); dir;) {
        dir = candidate(file, dir, arg);
        if (executable(file, &st, true)) return launcher(&st);
    }
    fallback();
}

static const char *resolve_target(const char *name, const char *alias,
                                  const char *configured, char *out) {
    struct statx st;
    if (metadata(AT_FDCWD, "/proc/self/exe", 0, &st)) fallback();
    self = identity(&st);
    // Also exclude the old entry point, e.g. a user-created link to switcher.
    if (switcher_path(out, false) && !metadata(AT_FDCWD, out, 0, &st))
        control = identity(&st);
    if (configured) {
        if (*configured != '/' || !executable(configured, &st, false) || script_loops(configured))
            fallback();
        return configured;
    }
    const char *path = search_path();
    for (; name; name = alias, alias = NULL) {
        for (const char *dir = path; dir;) {
            dir = candidate(out, dir, name);
            if (executable(out, &st, false) && !script_loops(out)) return out;
        }
    }
    fallback();
}

// Launch cache v1 (switcher-core/launch_cache.rs). The fixed-width loads
// below are unaligned and little endian, including on the WAL stamp.
typedef unsigned char byte;
enum { FLAGS = 176, SLOTS = 180, POOL = SLOTS + COUNT * 8, LIMIT = 4096 };
_Static_assert(POOL == 236, "unexpected v1 provider count");
_Static_assert(LIMIT <= PATH_MAX, "v1 profile paths must fit the home buffer");

static uint16_t le16(const byte *p) {
    return p[0] | (uint16_t)p[1] << 8;
}

static uint32_t le32(const byte *p) {
    return le16(p) | (uint32_t)le16(p + 2) << 16;
}

static uint64_t le64(const byte *p) {
    return le32(p) | (uint64_t)le32(p + 4) << 32;
}

static int open_file(const char *path, struct statx *st, size_t minimum) {
    int fd = open_read(path, O_NOFOLLOW | O_NONBLOCK);
    if (fd < 0 || metadata(fd, "", AT_EMPTY_PATH, st)
        || !S_ISREG(st->stx_mode) || st->stx_size < minimum) fallback();
    return fd;
}

static void read_exact(int fd, byte *bytes, size_t size) {
    while (size) {
        long n = call(SYS_read, fd, (long)bytes, size, 0, 0);
        if (n <= 0) fallback();
        bytes += n;
        size -= n;
    }
    close_fd(fd);
}

static size_t read_cache(const char *path, uint32_t owner, byte *cache) {
    struct statx st;
    int fd = open_file(path, &st, POOL);
    size_t size = st.stx_size;
    if (st.stx_uid != owner || (st.stx_mode & 0022) || size > LIMIT) fallback();
    read_exact(fd, cache, size);
    uint32_t hash = 0x811c9dc5;
    for (size_t i = 16; i < size; ++i) hash = (hash ^ cache[i]) * 0x01000193u;
    if (!same_bytes(cache, "SWLNCH01", 8) || le32(cache + 8) != size
        || le32(cache + 12) != hash || cache[FLAGS] > 1 || cache[177] > 1
        || cache[178] > 1 || cache[179]) fallback();
    return size;
}

static void check_stamp(char *db, size_t len, uint32_t owner, const byte *cache) {
    struct statx st;
    byte hdr[100];
    int fd = open_file(db, &st, sizeof(hdr));
    read_exact(fd, hdr, sizeof(hdr));
    if (st.stx_uid != owner || device(&st) != le64(cache + 16)
        || st.stx_ino != le64(cache + 24) || st.stx_size != le64(cache + 32)
        || (uint64_t)st.stx_mtime.tv_sec != le64(cache + 40)
        || st.stx_mtime.tv_nsec != le64(cache + 48)
        || (uint64_t)st.stx_ctime.tv_sec != le64(cache + 56)
        || st.stx_ctime.tv_nsec != le64(cache + 64)
        || !same_bytes(hdr, "SQLite format 3", 16) || !same_bytes(hdr + 60, "\0\0\0\1", 4)
        || !same_bytes(cache + 72, hdr + 24, 8) || !same_bytes(cache + 80, hdr + 40, 4)
        || !same_bytes(cache + 84, hdr + 60, 4) || !same_bytes(cache + 88, hdr + 92, 4)
        || le64(cache + 92)) fallback();

    uint32_t mode = le32(cache + 100);
    append(db, len, "-shm");
    if (mode == 0) {
        for (size_t i = 104; i < FLAGS; ++i)
            if (cache[i]) fallback();
        if (metadata(AT_FDCWD, db, AT_SYMLINK_NOFOLLOW, &st) != -ENOENT) fallback();
        append(db, len, "-wal");
        long rc = metadata(AT_FDCWD, db, AT_SYMLINK_NOFOLLOW, &st);
        if (rc != -ENOENT && (rc || !S_ISREG(st.stx_mode) || st.stx_size)) fallback();
    } else if (mode == 1) {
        byte shm[96];
        fd = open_file(db, &st, sizeof(shm));
        if (st.stx_ino != le64(cache + 120)) fallback();
        append(db, len, "-wal");
        if (metadata(AT_FDCWD, db, AT_SYMLINK_NOFOLLOW, &st) || !S_ISREG(st.stx_mode)
            || st.stx_ino != le64(cache + 104) || st.stx_size != le64(cache + 112)) fallback();
        read_exact(fd, shm, sizeof(shm));
        if (!same_bytes(shm, shm + 48, 48) || !same_bytes(shm, cache + 128, 48)) fallback();
    } else {
        fallback();
    }
    db[len] = 0;
}

// Rust requires UTF-8, no embedded NUL, and a non-blank single component for
// managed IDs. Defer IDs needing Unicode whitespace classification to Rust.
static void check_value(const byte *p, size_t len, bool managed) {
    bool visible = false;
    for (size_t i = 0; i < len; ++i) {
        byte b = p[i];
        if (!b || (managed && b == '/')) fallback();
        if (b < 128) {
            if (b != ' ' && (b < 9 || b > 13)) visible = true;
            continue;
        }
        if (b < 0xc2 || b > 0xf4) fallback();
        size_t extra = b < 0xe0 ? 1 : b < 0xf0 ? 2 : 3;
        if (i + extra >= len) fallback();
        byte next = p[i+1];
        if ((b == 0xe0 && next < 0xa0) || (b == 0xed && next >= 0xa0)
            || (b == 0xf0 && next < 0x90) || (b == 0xf4 && next >= 0x90)) fallback();
        while (extra--)
            if ((p[++i] & 0xc0) != 0x80) fallback();
    }
    if (managed && (!visible || equal((const char *)p, ".") || equal((const char *)p, "..")))
        fallback();
}

static bool profile(enum provider provider, char *home) {
    char db[PATH_MAX];
    const char *path = env("SWITCHER_STATE_DB");
    size_t len;
    if (path) {
        len = append(db, 0, path);
    } else {
        const char *state = env("XDG_STATE_HOME");
        if (state) {
            len = append(db, 0, state);
        } else {
            const char *base = env("HOME");
            if (!base) return false;
            len = join(db, append(db, 0, base), ".local/state");
        }
        len = join(db, len, "switcher/state.db");
    }
    struct statx st;
    long rc = metadata(AT_FDCWD, db, AT_SYMLINK_NOFOLLOW, &st);
    if (rc == -ENOENT) return false;
    if (rc || !S_ISREG(st.stx_mode)) fallback();

    byte cache[LIMIT];
    append(db, len, ".launch");
    size_t size = read_cache(db, st.stx_uid, cache);
    db[len] = 0;
    check_stamp(db, len, st.stx_uid, cache);
    if (cache[176] || (provider == CODEX && !cache[177]) || (provider == AGY && !cache[178]))
        return false;

    const byte *slot = cache + SLOTS + 8 * provider;
    size_t off = le16(slot + 2), n = le16(slot + 4);
    if (slot[1] || le16(slot + 6)) fallback();
    if (!slot[0] && !off && !n) return false;
    if (off < POOL || !n || off + n >= size || cache[off+n]) fallback();
    check_value(cache + off, n, slot[0] == 2);
    const char *value = (const char *)cache + off;
    if (slot[0] == 1) {
        copy(home, value, n);
    } else if (slot[0] == 2) {
        const char *root = env("SWITCHER_PROFILE_ROOT");
        size_t pos = root ? append(home, 0, root)
                          : join(home, copy(home, db, parent(db, len)), "profiles");
        pos = join(home, pos, providers[provider].id);
        join(home, pos, value);
    } else {
        fallback();
    }
    if (*home != '/') fallback();
    return true;
}

static uint32_t effective_uid(char **env_end) {
    const uintptr_t *aux = (const uintptr_t *)(env_end + 1);
    for (; aux[0] != AT_NULL; aux += 2)
        if (aux[0] == AT_EUID) return aux[1];
    return call(SYS_geteuid, 0, 0, 0, 0, 0);
}

static void check_home(const char *home, uint32_t uid) {
    int fd = open_read(home, O_DIRECTORY | O_NOFOLLOW);
    struct statx st;
    if (fd < 0 || metadata(fd, "", AT_EMPTY_PATH, &st) || !S_ISDIR(st.stx_mode)
        || (st.stx_mode & 0522) != 0500 || st.stx_uid != uid) fallback();

    char proc[32], canon[PATH_MAX];
    size_t n = copy(proc, "/proc/self/fd/", sizeof("/proc/self/fd/") - 1);
    unsigned divisor = 1;
    while ((unsigned)fd / divisor >= 10) divisor *= 10;
    do {
        proc[n++] = '0' + (unsigned)fd / divisor % 10;
        divisor /= 10;
    } while (divisor);
    proc[n] = 0;
    if (read_link(proc, canon) < 0 || !equal(canon, home)) fallback();
    close_fd(fd);
}

struct setting { const char *key, *child; };
static const struct setting xdg[] = {
    {"XDG_CONFIG_HOME", "config"}, {"XDG_DATA_HOME", "data"},
    {"XDG_STATE_HOME", "state"}, {"XDG_CACHE_HOME", "cache"},
};

static size_t settings(enum provider p, const char *home, struct setting *set) {
    const char *key = providers[p].home_key;
    if (p == CODEX || p == CLAUDE) {
        const char *caller = env(key);
        if (caller && !equal(caller, home)) fallback();
        if (p == CLAUDE) {
            const char *secure = env("CLAUDE_SECURESTORAGE_CONFIG_DIR");
            if (secure && !equal(secure, home)) fallback();
        }
    }
    if (p == AGY) {
        for (char **arg = argv + 1; *arg && !equal(*arg, "--"); ++arg)
            if (after_key(*arg, "--gemini-dir") || after_key(*arg, "--app-data-dir"))
                return 0;
    }
    size_t n = 0;
    if (key) set[n++] = (struct setting){key, NULL};
    if (p == AGY) set[n++] = (struct setting){"GEMINI_HOME", ".gemini"};
    if (p == GROK || p == OPENCODE || p == GEMINI || p == COPILOT)
        for (size_t i = 0; i < sizeof(xdg) / sizeof(*xdg); ++i) set[n++] = xdg[i];
    return n;
}

static size_t format_setting(char *out, enum provider p, const char *home, struct setting set) {
    static const char native[] = "/.local/share/opencode";
    size_t pos = append(out, append(out, 0, set.key), "=");
    size_t n = length(home);
    if (p == OPENCODE && equal(set.key, "XDG_DATA_HOME") && n >= sizeof(native) - 1
        && equal(home + n - (sizeof(native) - 1), native)) {
        size_t dir = parent(home, n) - 1;
        if (pos + dir >= PATH_MAX) fallback();
        return pos + copy(out + pos, home, dir);
    }
    pos = append(out, pos, home);
    return set.child ? join(out, pos, set.child) : pos;
}

static bool remove_entry(const char *entry, enum provider p, const struct setting *set, size_t count) {
    if (after_key(entry, "SWITCHER_SHIM_TARGET")) return true;
    if (!count) return false;
    for (const char *const *key = providers[p].strip; *key; ++key)
        if (after_key(entry, *key)) return true;
    for (size_t i = 0; i < count; ++i)
        if (after_key(entry, set[i].key)) return true;
    return false;
}

_Noreturn void shim_start(uintptr_t *stack) {
    argv = (char **)(stack + 1);
    orig_envp = argv + stack[0] + 1;
    if (!argv[0]) fallback();
    const char *name = argv[0] + parent(argv[0], length(argv[0]));
    enum provider p = CLAUDE;
    const char *alias = NULL;
    if (equal(name, "agy")) {
        p = AGY;
        alias = providers[AGY].id;
    } else {
        while (p < COUNT && !equal(name, providers[p].id)) ++p;
        if (p == COUNT) fallback();
        if (p == AGY) alias = "agy";
    }

    char file[PATH_MAX], home[PATH_MAX];
    const char *configured = env("SWITCHER_SHIM_TARGET");
    const char *target = resolve_target(name, alias, configured, file);
    bool managed = profile(p, home);
    if (!managed && !configured) {
        execute(target, argv, orig_envp);
        fallback();
    }

    size_t envc = 0;
    while (orig_envp[envc])
        if (++envc > 4096) fallback(); // Bound stack use for unusual environments.
    struct setting set[5];
    size_t count = 0;
    if (managed) {
        check_home(home, effective_uid(orig_envp + envc));
        count = settings(p, home, set);
    }
    char *new_envp[envc + count + 1];
    // Pack the assignments together so short profile paths touch one page.
    char additions[5 * PATH_MAX];
    char *next = additions;
    size_t n = 0;
    for (size_t i = 0; i < envc; ++i)
        if (!remove_entry(orig_envp[i], p, set, count)) new_envp[n++] = orig_envp[i];
    for (size_t i = 0; i < count; ++i) {
        new_envp[n++] = next;
        next += format_setting(next, p, home, set[i]) + 1;
    }
    new_envp[n] = NULL;
    execute(target, argv, new_envp);
    fallback();
}
