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

// Share the syscall sequences to keep the static shim within two pages.
static __attribute__((noinline)) long metadata(int fd, const char *path, int flags,
                                               unsigned mask, struct statx *st) {
    return call(SYS_statx, fd, (long)path, flags, mask, (long)st);
}

static long target_metadata(const char *path, struct statx *st) {
    return metadata(AT_FDCWD, path, 0, STATX_TYPE | STATX_MODE | STATX_INO, st);
}

static __attribute__((noinline)) long open_read(int dirfd, const char *path, int flags) {
    return call(SYS_openat, dirfd, (long)path, O_RDONLY | O_CLOEXEC | flags, 0, 0);
}

static void close_fd(int fd) {
    call(SYS_close, fd, 0, 0, 0, 0);
}

static __attribute__((noinline)) long read_link(const char *path, char *buf) {
    long n = call(SYS_readlinkat, AT_FDCWD, (long)path, (long)buf, PATH_MAX, 0);
    if (n <= 0 || n >= PATH_MAX) return -1;
    buf[n] = 0;
    return n;
}

static __attribute__((noinline)) void execute(const char *path, char **args, char **envp) {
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
    size_t dir = n + 1;
    for (int i = adjacent ? 1 : 3; i; --i) {
        dir = parent(out, dir - 1);
        if (!dir) return false;
    }
    size_t len = length(suffix);
    if (dir + len >= PATH_MAX) return false;
    copy(out + dir, suffix, len);
    return true;
}

// The original argument and environment vectors are never modified, even
// when execve fails after the complete replacement environment was built.
struct identity { uint64_t dev, ino; };
enum env_key {
    ENV_PATH, ENV_HOME, ENV_STATE, ENV_DB, ENV_TARGET, ENV_ROOT,
    ENV_CODEX, ENV_CLAUDE, ENV_SECURE, ENV_COUNT
};
struct env_view { const char *value[ENV_COUNT]; };
struct ctx {
    struct env_view env;
    char **argv, **orig_envp;
    struct identity self, control;
};

static _Noreturn void fallback(const struct ctx *ctx) {
    char path[PATH_MAX];
    if (switcher_path(path, false)) execute(path, ctx->argv, ctx->orig_envp);
    if (switcher_path(path, true)) execute(path, ctx->argv, ctx->orig_envp);
    static const char error[] = "switcher: cannot exec fallback\n";
    call(SYS_write, 2, (long)error, sizeof(error) - 1, 0, 0);
    call(SYS_exit_group, 126, 0, 0, 0, 0);
    __builtin_unreachable();
}

static size_t append(const struct ctx *ctx, char *out, size_t n, const char *s) {
    for (; n < PATH_MAX; ++n, ++s) {
        out[n] = *s;
        if (!*s) return n;
    }
    fallback(ctx);
}

static size_t join(const struct ctx *ctx, char *out, size_t n, const char *s) {
    if (n && out[n-1] != '/') n = append(ctx, out, n, "/");
    return append(ctx, out, n, s);
}

// Match an exact key, also used for --option and --option=value.
static const char *after_key(const char *s, const char *key) {
    while (*key && *key == *s) { ++key; ++s; }
    return !*key && (*s == '=' || !*s) ? s : NULL;
}

// Order, provider IDs and auth overrides mirror switcher-core/domain.rs.
enum provider { CLAUDE, CODEX, AGY, GROK, OPENCODE, GEMINI, COPILOT, COUNT };
static const struct {
    const char *const id, *const home_key;
    // NUL-separated keys terminated by an empty key, without per-key pointers.
    const char *const strip;
} providers[COUNT] __attribute__((aligned(8))) = {
    [CLAUDE]   = {"claude", "CLAUDE_CONFIG_DIR",
                  "ANTHROPIC_API_KEY\0ANTHROPIC_AUTH_TOKEN\0CLAUDE_CODE_OAUTH_TOKEN\0"
                  "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR\0"},
    [CODEX]    = {"codex", "CODEX_HOME", "OPENAI_API_KEY\0CODEX_API_KEY\0"},
    [AGY]      = {"antigravity", "HOME", ""},
    [GROK]     = {"grok", "GROK_HOME", "GROK_API_KEY\0XAI_API_KEY\0"},
    [OPENCODE] = {"opencode", NULL,
                  "OPENCODE_AUTH_CONTENT\0OPENCODE_GO_API_KEY\0OPENCODE_CONFIG\0"
                  "OPENCODE_CONFIG_DIR\0OPENCODE_CONFIG_CONTENT\0OPENCODE_TEST_HOME\0"},
    [GEMINI]   = {"gemini", "GEMINI_CLI_HOME",
                  "GEMINI_API_KEY\0GOOGLE_API_KEY\0GOOGLE_APPLICATION_CREDENTIALS\0"},
    [COPILOT]  = {"copilot", "COPILOT_HOME", "COPILOT_GITHUB_TOKEN\0GH_TOKEN\0GITHUB_TOKEN\0"},
};

static uint64_t device(const struct statx *st) {
    uint32_t maj = st->stx_dev_major, min = st->stx_dev_minor;
    return ((uint64_t)(maj & 0xfffff000u) << 32) | ((uint64_t)(maj & 0xfffu) << 8)
         | ((uint64_t)(min & 0xffffff00u) << 12) | (min & 0xffu);
}

static struct identity identity(const struct statx *st) {
    // Only equality matters here. Keep the two device numbers together.
    uint64_t dev = ((uint64_t)st->stx_dev_minor << 32) | st->stx_dev_major;
    return (struct identity){dev, st->stx_ino};
}

static bool launcher(const struct ctx *ctx, const struct statx *st) {
    struct identity file = identity(st);
    return (file.dev == ctx->self.dev && file.ino == ctx->self.ino)
        || (file.dev == ctx->control.dev && file.ino == ctx->control.ino);
}

// A target search skips the shim. An env interpreter search must stop at
// the first executable, even if it is the shim, to detect the loop.
static bool executable(const struct ctx *ctx, const char *path, struct statx *st, bool interpreter) {
    long rc = target_metadata(path, st);
    if (rc == -ENOENT) return false;
    if (rc) fallback(ctx);
    if ((!interpreter && launcher(ctx, st)) || !S_ISREG(st->stx_mode)) return false;
    rc = call(SYS_faccessat2, AT_FDCWD, (long)path, X_OK, AT_EACCESS, 0);
    if (rc == -ENOSYS) fallback(ctx);
    return rc == 0;
}

// Validate only the directory we need. Leave normalization to Rust for
// empty, relative, or noncanonical entries, but allow names like .local.
static const char *candidate(const struct ctx *ctx, char *out, const char *dir,
                             const char *name, size_t name_len) {
    if (*dir != '/') fallback(ctx);
    size_t n = 0;
    const char *p = dir;
    while (*p && *p != ':') {
        if (*p == '/') {
            const char *part = p + 1;
            if (*part == '/') fallback(ctx);
            if (*part == '.') {
                ++part;
                if (*part == '.') ++part;
                if (!*part || *part == ':' || *part == '/') fallback(ctx);
            }
        }
        // Reserve space for the separator, basename and NUL.
        if (n >= PATH_MAX - name_len - 2) fallback(ctx);
        out[n++] = *p++;
    }
    if (n > 1) {
        if (p[-1] == '/') fallback(ctx);
        out[n++] = '/';
    }
    copy(out + n, name, name_len);
    return *p ? p + 1 : NULL;
}

static bool space(char c) {
    return c == ' ' || c == '\t';
}

// As in launch.rs, env resolves its single command to the first executable,
// including a shim. Do not recursively interpret another script.
static bool script_loops(const struct ctx *ctx, const char *path) {
    char buf[257];
    int fd = open_read(AT_FDCWD, path, O_NONBLOCK);
    if (fd == -EACCES) return false; // Execute-only target.
    if (fd < 0) fallback(ctx);
    size_t n = 0;
    while (n < 256) {
        long got = call(SYS_read, fd, (long)(buf + n), 256 - n, 0, 0);
        if (got < 0) fallback(ctx);
        if (!got) break;
        n += got;
        // A native target wins immediately. execve closes its O_CLOEXEC fd.
        if (n >= 2 && (buf[0] != '#' || buf[1] != '!')) return false;
    }
    if (n < 2) return false;
    size_t end = 2;
    while (end < n && buf[end] != '\n') {
        if (!buf[end]) fallback(ctx);
        ++end;
    }
    if (end == 256) fallback(ctx);
    while (end > 2 && space(buf[end-1])) --end;
    buf[end] = 0;
    char *interp = buf + 2;
    while (space(*interp)) ++interp;
    char *arg = interp;
    while (*arg && !space(*arg)) ++arg;
    if (*arg) *arg++ = 0;
    struct statx st;
    if (!*interp || target_metadata(interp, &st)) fallback(ctx);
    bool loop = launcher(ctx, &st);
    if (!loop && !equal(interp, "/usr/bin/env") && !equal(interp, "/bin/env")) return false;
    close_fd(fd); // A loop or env interpreter may resume the PATH search.
    if (loop) return true;
    while (space(*arg)) ++arg;
    if (!*arg || *arg == '-') fallback(ctx);
    bool slash = false;
    for (char *p = arg; *p; ++p) {
        if (space(*p) || *p == '=') fallback(ctx);
        if (*p == '/') slash = true;
    }
    if (slash) {
        if (!executable(ctx, arg, &st, true)) fallback(ctx);
        return launcher(ctx, &st);
    }
    char file[PATH_MAX];
    size_t arg_len = length(arg);
    for (const char *dir = ctx->env.value[ENV_PATH]; dir;) {
        dir = candidate(ctx, file, dir, arg, arg_len);
        if (executable(ctx, file, &st, true)) return launcher(ctx, &st);
    }
    fallback(ctx);
}

// The installed provider links live at <prefix>/lib/switcher/bin/<name>.
// Other invocations need the real shim location from /proc/self/exe.
static bool control_path(char *out, const char *execfn, const char *name, size_t name_len) {
    static const char suffix[] = "/lib/switcher/bin/";
    if (execfn && *execfn == '/') {
        size_t prefix = length(execfn) - name_len - (sizeof(suffix) - 1);
        // The size bound also rejects underflow for short paths.
        if (prefix <= PATH_MAX - sizeof("/bin/switcher")
            && same_bytes(execfn + prefix, suffix, sizeof(suffix) - 1)
            && equal(execfn + prefix + sizeof(suffix) - 1, name)) {
            copy(out, execfn, prefix);
            copy(out + prefix, "/bin/switcher", sizeof("/bin/switcher") - 1);
            return true;
        }
    }
    return switcher_path(out, false);
}

static const char *resolve_target(struct ctx *ctx, const char *name, const char *alias,
                                  const char *configured, const char *execfn, char *out) {
    struct statx st;
    if (target_metadata("/proc/self/exe", &st)) fallback(ctx);
    ctx->self = identity(&st);
    // Also exclude the old entry point, e.g. a user-created link to switcher.
    size_t name_len = length(name);
    if (control_path(out, execfn, name, name_len) && !target_metadata(out, &st))
        ctx->control = identity(&st);
    if (configured) {
        if (*configured != '/' || !executable(ctx, configured, &st, false)
            || script_loops(ctx, configured))
            fallback(ctx);
        return configured;
    }
    const char *path = ctx->env.value[ENV_PATH];
    for (;;) {
        for (const char *dir = path; dir;) {
            dir = candidate(ctx, out, dir, name, name_len);
            if (executable(ctx, out, &st, false) && !script_loops(ctx, out)) return out;
        }
        if (!alias) fallback(ctx);
        name = alias;
        name_len = length(alias); // Once before the alias PATH scan.
        alias = NULL;
    }
}

// Launch cache v1 (switcher-core/launch_cache.rs). The fixed-width loads
// below are unaligned and little endian, including on the WAL stamp.
typedef unsigned char byte;
enum { FLAGS = 176, SLOTS = 180, POOL = SLOTS + COUNT * 8, LIMIT = 4096 };
_Static_assert(POOL == 236, "unexpected v1 provider count");
_Static_assert(LIMIT <= PATH_MAX, "v1 profile paths must fit the home buffer");

// Both supported targets are little endian. Fixed-size copies permit
// unaligned loads without violating C alignment or aliasing rules.
_Static_assert(__BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__, "little-endian shim required");

static uint16_t le16(const byte *p) {
    uint16_t value;
    __builtin_memcpy(&value, p, sizeof(value));
    return value;
}

static uint32_t le32(const byte *p) {
    uint32_t value;
    __builtin_memcpy(&value, p, sizeof(value));
    return value;
}

static uint64_t le64(const byte *p) {
    uint64_t value;
    __builtin_memcpy(&value, p, sizeof(value));
    return value;
}

// One-shot descriptors stay open until execve (all use O_CLOEXEC).
static void check_file(const struct ctx *ctx, int fd, struct statx *st, size_t minimum) {
    if (fd < 0 || metadata(fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS, st)
        || !S_ISREG(st->stx_mode) || st->stx_size < minimum) fallback(ctx);
}

static void read_exact(const struct ctx *ctx, int fd, byte *bytes, size_t size) {
    while (size) {
        long n = call(SYS_read, fd, (long)bytes, size, 0, 0);
        if (n <= 0) fallback(ctx);
        bytes += n;
        size -= n;
    }
}

// Suppress sequential readahead for the short SQLite and WAL index headers.
static void read_header(const struct ctx *ctx, int fd, byte *bytes, size_t size) {
    call(SYS_fadvise64, fd, 0, 0, POSIX_FADV_RANDOM, 0);
    read_exact(ctx, fd, bytes, size);
}

static size_t read_cache(const struct ctx *ctx, int dirfd, const char *path, uint32_t owner, byte *cache) {
    struct statx st;
    int fd = open_read(dirfd, path, O_NOFOLLOW | O_NONBLOCK);
    check_file(ctx, fd, &st, POOL);
    size_t size = st.stx_size;
    if (st.stx_uid != owner || (st.stx_mode & 0022) || size > LIMIT) fallback(ctx);
    read_exact(ctx, fd, cache, size);
    uint32_t hash = 0x811c9dc5;
    for (size_t i = 16; i < size; ++i) hash = (hash ^ cache[i]) * 0x01000193u;
    // The flags word contains three boolean bytes and a reserved zero byte.
    if (!same_bytes(cache, "SWLNCH01", 8) || le32(cache + 8) != size
        || le32(cache + 12) != hash || (le32(cache + FLAGS) & ~0x00010101u)) fallback(ctx);
    return size;
}

// Keep cache verification out of the launch frame to fit the two-page shim.
static __attribute__((noinline)) size_t check_stamp(const struct ctx *ctx, int dirfd, int fd,
                                                    char *base, char *suffix, byte *cache) {
    struct statx st;
    byte hdr[100];
    check_file(ctx, fd, &st, sizeof(hdr));
    size_t size = read_cache(ctx, dirfd, base, st.stx_uid, cache);
    read_header(ctx, fd, hdr, sizeof(hdr));
    // SQLite stores user_version at offset 60 in big-endian byte order.
    if (device(&st) != le64(cache + 16)
        || st.stx_ino != le64(cache + 24) || st.stx_size != le64(cache + 32)
        || (uint64_t)st.stx_mtime.tv_sec != le64(cache + 40)
        || st.stx_mtime.tv_nsec != le64(cache + 48)
        || (uint64_t)st.stx_ctime.tv_sec != le64(cache + 56)
        || st.stx_ctime.tv_nsec != le64(cache + 64)
        || !same_bytes(hdr, "SQLite format 3", 16) || __builtin_bswap32(le32(hdr + 60)) != 1
        || le64(cache + 72) != le64(hdr + 24) || le32(cache + 80) != le32(hdr + 40)
        || le32(cache + 84) != le32(hdr + 60) || le32(cache + 88) != le32(hdr + 92)
        || le64(cache + 92)) fallback(ctx);

    uint32_t mode = le32(cache + 100);
    byte shm[96];
    copy(suffix, "-shm", 4);
    if (mode == 0) {
        for (size_t i = 104; i < FLAGS; ++i)
            if (cache[i]) fallback(ctx);
        if (metadata(dirfd, base, AT_SYMLINK_NOFOLLOW, STATX_BASIC_STATS, &st) != -ENOENT)
            fallback(ctx);
    } else if (mode == 1) {
        fd = open_read(dirfd, base, O_NOFOLLOW | O_NONBLOCK);
        check_file(ctx, fd, &st, sizeof(shm));
        if (st.stx_ino != le64(cache + 120)) fallback(ctx);
    } else {
        fallback(ctx);
    }
    copy(suffix, "-wal", 4);
    long rc = metadata(dirfd, base, AT_SYMLINK_NOFOLLOW, STATX_BASIC_STATS, &st);
    // In mode 0 the cached WAL size was verified zero, and a missing WAL is also valid.
    if (mode == 0 && rc == -ENOENT) return size;
    if (rc || !S_ISREG(st.stx_mode) || st.stx_size != le64(cache + 112)) fallback(ctx);
    if (mode == 1) {
        if (st.stx_ino != le64(cache + 104)) fallback(ctx);
        read_header(ctx, fd, shm, sizeof(shm));
        if (!same_bytes(shm, shm + 48, 48) || !same_bytes(shm, cache + 128, 48)) fallback(ctx);
    }
    return size;
}

// Rust requires UTF-8, no embedded NUL, and a non-blank single component for
// managed IDs. Defer IDs needing Unicode whitespace classification to Rust.
static void check_value(const struct ctx *ctx, const byte *p, size_t len, bool managed) {
    bool visible = false;
    for (size_t i = 0; i < len; ++i) {
        byte b = p[i];
        if (!b || (managed && b == '/')) fallback(ctx);
        if (b < 128) {
            if (b != ' ' && (b < 9 || b > 13)) visible = true;
            continue;
        }
        if (b < 0xc2 || b > 0xf4) fallback(ctx);
        size_t extra = b < 0xe0 ? 1 : b < 0xf0 ? 2 : 3;
        if (i + extra >= len) fallback(ctx);
        byte next = p[i+1];
        if ((b == 0xe0 && next < 0xa0) || (b == 0xed && next >= 0xa0)
            || (b == 0xf0 && next < 0x90) || (b == 0xf4 && next >= 0x90)) fallback(ctx);
        while (extra--)
            if ((p[++i] & 0xc0) != 0x80) fallback(ctx);
    }
    if (managed && (!visible || equal((const char *)p, ".") || equal((const char *)p, "..")))
        fallback(ctx);
}

static bool profile(const struct ctx *ctx, enum provider provider, char *home, char *db) {
    const char *path = ctx->env.value[ENV_DB];
    size_t len;
    if (path) {
        len = append(ctx, db, 0, path);
    } else {
        const char *state = ctx->env.value[ENV_STATE];
        if (state) {
            len = append(ctx, db, 0, state);
        } else {
            const char *base = ctx->env.value[ENV_HOME];
            if (!base) return false;
            len = join(ctx, db, append(ctx, db, 0, base), ".local/state");
        }
        len = join(ctx, db, len, "switcher/state.db");
    }
    size_t dir = parent(db, len);
    copy(home, db, dir); // Also the default managed profile prefix.
    int dirfd = open_read(AT_FDCWD, dir ? home : ".", O_PATH | O_DIRECTORY);
    if (dirfd == -ENOENT) return false;
    char *base = db + dir;
    if (dirfd < 0 || (dir && !*base)) fallback(ctx);
    int fd = open_read(dirfd, base, O_NOFOLLOW | O_NONBLOCK);
    if (fd == -ENOENT) return false;

    byte cache[LIMIT];
    append(ctx, db, len, ".launch"); // Also reserves space for -shm and -wal.
    size_t size = check_stamp(ctx, dirfd, fd, base, db + len, cache);
    if (cache[176] || (provider == CODEX && !cache[177]) || (provider == AGY && !cache[178]))
        return false;

    const byte *slot = cache + SLOTS + 8 * provider;
    size_t off = le16(slot + 2), n = le16(slot + 4);
    if (slot[1] || le16(slot + 6)) fallback(ctx);
    if (!slot[0] && !off && !n) return false;
    if (off < POOL || !n || off + n >= size || cache[off+n]) fallback(ctx);
    check_value(ctx, cache + off, n, slot[0] == 2);
    const char *value = (const char *)cache + off;
    if (slot[0] == 1) {
        copy(home, value, n);
    } else if (slot[0] == 2) {
        const char *root = ctx->env.value[ENV_ROOT];
        size_t pos = root ? append(ctx, home, 0, root)
                          : join(ctx, home, dir, "profiles");
        pos = join(ctx, home, pos, providers[provider].id);
        join(ctx, home, pos, value);
    } else {
        fallback(ctx);
    }
    if (*home != '/') fallback(ctx);
    return true;
}

static uint32_t scan_auxv(char **env_end, const char **execfn) {
    const uintptr_t *aux = (const uintptr_t *)(env_end + 1);
    uint32_t uid = UINT32_MAX;
    for (; aux[0] != AT_NULL; aux += 2) {
        if (aux[0] == AT_EUID) uid = aux[1];
        if (aux[0] == AT_EXECFN) *execfn = (const char *)aux[1];
    }
    return uid == UINT32_MAX ? call(SYS_geteuid, 0, 0, 0, 0, 0) : uid;
}

static void check_home(const struct ctx *ctx, const char *home, uint32_t uid, char *canon) {
    int fd = open_read(AT_FDCWD, home, O_PATH | O_DIRECTORY | O_NOFOLLOW);
    struct statx st;
    if (fd < 0 || metadata(fd, "", AT_EMPTY_PATH, STATX_TYPE | STATX_MODE | STATX_UID, &st)
        || !S_ISDIR(st.stx_mode)
        || (st.stx_mode & 0522) != 0500 || st.stx_uid != uid) fallback(ctx);

    static const char prefix[] = "/proc/self/fd/";
    char proc[sizeof(prefix) + 10]; // Up to ten decimal digits for a nonnegative int.
    char *path = proc + sizeof(proc);
    *--path = 0;
    do {
        *--path = '0' + fd % 10;
        fd /= 10;
    } while (fd);
    path -= sizeof(prefix) - 1;
    __builtin_memcpy(path, prefix, sizeof(prefix) - 1);
    if (read_link(path, canon) < 0 || !equal(canon, home)) fallback(ctx);
}

// Antigravity uses the first child alone. The XDG providers use the rest.
enum { GEMINI_DIR, XDG_CONFIG, XDG_DATA, XDG_STATE, XDG_CACHE, CHILD_COUNT };
enum { SETTING_OVERHEAD = 32, MAX_KEYS = 32, MAX_ENV = 4096 };
struct child_setting { char key[16], child[8]; };
static const struct child_setting children[CHILD_COUNT] __attribute__((aligned(8))) = {
    [GEMINI_DIR] = {"GEMINI_HOME", ".gemini"},
    [XDG_CONFIG] = {"XDG_CONFIG_HOME", "config"},
    [XDG_DATA] = {"XDG_DATA_HOME", "data"},
    [XDG_STATE] = {"XDG_STATE_HOME", "state"},
    [XDG_CACHE] = {"XDG_CACHE_HOME", "cache"},
};

static bool apply_settings(const struct ctx *ctx, enum provider p, const char *home) {
    if (p == CODEX || p == CLAUDE) {
        const char *caller = ctx->env.value[p == CODEX ? ENV_CODEX : ENV_CLAUDE];
        if (caller && !equal(caller, home)) fallback(ctx);
        if (p == CLAUDE) {
            const char *secure = ctx->env.value[ENV_SECURE];
            if (secure && !equal(secure, home)) fallback(ctx);
        }
    }
    if (p == AGY) {
        for (char **arg = ctx->argv + 1; *arg && !equal(*arg, "--"); ++arg)
            if (after_key(*arg, "--gemini-dir") || after_key(*arg, "--app-data-dir"))
                return false;
    }
    return true;
}

static size_t format_setting(const struct ctx *ctx, char *out, enum provider p,
                             const char *home, size_t n, const char *key, const char *child) {
    static const char native[] = "/.local/share/opencode";
    size_t pos = length(key);
    // Reserve '=' and '/' plus the longest child including its NUL.
    if (pos + 2 + sizeof(children[0].child) > SETTING_OVERHEAD) fallback(ctx);
    copy(out, key, pos);
    out[pos++] = '=';
    if (p == OPENCODE && child == children[XDG_DATA].child && n >= sizeof(native) - 1
        && equal(home + n - (sizeof(native) - 1), native)) {
        n -= sizeof("/opencode") - 1;
        child = NULL;
    }
    if (pos + n >= PATH_MAX) fallback(ctx);
    pos += copy(out + pos, home, n);
    return child ? join(ctx, out, pos, child) : pos;
}

struct drops { uint64_t always, managed; };

static size_t scan_env(struct ctx *ctx, enum provider p, struct drops *drop,
                       const char **keys, const char **child, size_t *count) {
    static const char *const capture[ENV_COUNT] __attribute__((aligned(8))) = {
        [ENV_PATH] = "PATH", [ENV_HOME] = "HOME", [ENV_STATE] = "XDG_STATE_HOME",
        [ENV_DB] = "SWITCHER_STATE_DB", [ENV_TARGET] = "SWITCHER_SHIM_TARGET",
        [ENV_ROOT] = "SWITCHER_PROFILE_ROOT", [ENV_CODEX] = "CODEX_HOME",
        [ENV_CLAUDE] = "CLAUDE_CONFIG_DIR", [ENV_SECURE] = "CLAUDE_SECURESTORAGE_CONFIG_DIR"
    };
    // Capture keys come first, followed by replacements and then strip-only keys.
    // A name can be both captured and replaced (e.g. HOME for Antigravity).
    for (size_t j = 0; j < ENV_COUNT; ++j) keys[j] = capture[j];
    size_t n = 0;
    if (providers[p].home_key) {
        keys[ENV_COUNT + n] = providers[p].home_key;
        child[n++] = NULL;
    }
    size_t first = p == AGY ? GEMINI_DIR : XDG_CONFIG;
    bool xdg = p == GROK || p == OPENCODE || p == GEMINI || p == COPILOT;
    size_t end = xdg ? CHILD_COUNT : XDG_CONFIG;
    for (size_t j = first; j < end; ++j) {
        keys[ENV_COUNT + n] = children[j].key;
        child[n++] = children[j].child;
    }
    *count = n;
    n += ENV_COUNT;
    for (const char *key = providers[p].strip; *key; key += length(key) + 1) {
        if (n == MAX_KEYS) fallback(ctx);
        keys[n++] = key;
    }

    // Index candidate keys by the low nibble of their first byte. Check exact
    // names in index order so capture precedes any managed drop for the same key.
    uint32_t initials[16] = {0};
    for (size_t j = 0; j < n; ++j) initials[*keys[j] & 15] |= 1u << j;
    size_t i = 0;
    for (; ctx->orig_envp[i]; ++i) {
        if (i == MAX_ENV) fallback(ctx);
        const char *entry = ctx->orig_envp[i];
        struct drops *word = &drop[i >> 6];
        uint64_t bit = 1ULL << (i & 63);
        // Initialize only the words we reach, including for a partial last word.
        if (!(i & 63)) *word = (struct drops){0};
        for (uint32_t matches = initials[*entry & 15]; matches; matches &= matches - 1) {
            unsigned j = __builtin_ctz(matches);
            const char *end = after_key(entry, keys[j]);
            if (!end) continue;
            if (j >= ENV_COUNT) {
                word->managed |= bit;
                break;
            }
            if (j == ENV_TARGET) word->always |= bit;
            // Mark every occurrence, but only capture the first assignment.
            if (*end == '=' && !ctx->env.value[j]) ctx->env.value[j] = end + 1;
        }
    }
    return i;
}

_Noreturn void shim_start(uintptr_t *stack) {
    char **argv = (char **)(stack + 1);
    char **orig_envp = argv + stack[0] + 1;
    struct ctx ctx;
    ctx.argv = argv;
    ctx.orig_envp = orig_envp;
    // Separate initializers avoid a libc memset call on AArch64.
    ctx.env = (struct env_view){0};
    ctx.control = (struct identity){0};
    if (!argv[0]) fallback(&ctx);
    const char *name = argv[0] + parent(argv[0], length(argv[0]));
    enum provider p = CLAUDE;
    const char *alias = NULL;
    if (equal(name, "agy")) {
        p = AGY;
        alias = providers[AGY].id;
    } else {
        while (p < COUNT && !equal(name, providers[p].id)) ++p;
        if (p == COUNT) fallback(&ctx);
        if (p == AGY) alias = "agy";
    }

    struct drops drop[MAX_ENV / 64];
    const char *keys[MAX_KEYS], *child[CHILD_COUNT];
    size_t count;
    size_t envc = scan_env(&ctx, p, drop, keys, child, &count);
    if (!ctx.env.value[ENV_PATH])
        ctx.env.value[ENV_PATH] = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

    char file[PATH_MAX], home[PATH_MAX];
    const char *configured = ctx.env.value[ENV_TARGET];
    const char *execfn = NULL;
    uint32_t uid = scan_auxv(orig_envp + envc, &execfn);
    const char *target = resolve_target(&ctx, name, alias, configured, execfn, file);
    char scratch[PATH_MAX]; // Reuse the database path buffer for the canonical home.
    bool managed = profile(&ctx, p, home, scratch);
    if (!managed && !configured) {
        execute(target, argv, orig_envp);
        fallback(&ctx);
    }

    if (managed) check_home(&ctx, home, uid, scratch);
    // An explicit Antigravity directory disables both replacements and drops.
    if (!managed || !apply_settings(&ctx, p, home)) count = 0;

    char *new_envp[envc + count + 1];
    size_t home_len = managed ? length(home) : 0;
    char additions[count ? count * (home_len + SETTING_OVERHEAD) : 1];
    char *next = additions;
    size_t n = 0;
    for (size_t i = 0; i < envc; ++i) {
        const struct drops *word = &drop[i >> 6];
        uint64_t mask = word->always | (count ? word->managed : 0);
        if (!(mask & (1ULL << (i & 63)))) new_envp[n++] = orig_envp[i];
    }
    for (size_t i = 0; i < count; ++i) {
        new_envp[n++] = next;
        next += format_setting(&ctx, next, p, home, home_len, keys[ENV_COUNT + i], child[i]) + 1;
    }
    new_envp[n] = NULL;
    execute(target, argv, new_envp);
    fallback(&ctx);
}
