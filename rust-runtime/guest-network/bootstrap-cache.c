/* Cache send rights for stable, launchd-declared services in this task's IPC
 * space. A cache miss always calls the firmware's liblaunch implementation. */
#include "imports.h"
#include <stdint.h>
#define FN(name, result, ...) ((result (*)(__VA_ARGS__))(uintptr_t)ADDR_##name)
typedef uint32_t Port;
extern int original_lookup(Port, const char *, Port *, int, const void *, uint32_t, uint32_t);

static const char *const services[] = {
    "com.apple.CARenderServer", "com.apple.PowerManagement.control",
    "com.apple.calaccessd", "com.apple.commcenter", "com.apple.bulletinboard.observerconnection",
    "com.apple.SystemConfiguration.configd", "com.apple.mobile.installd", "com.apple.fig.movie",
    "com.apple.wifi.manager", "com.apple.commcenter.mobile-helper",
    "com.apple.iohideventsystem", "com.apple.locationd.registration",
    "com.apple.coremedia.wirelessdisplayserver", "com.apple.mediaserverd",
    "com.apple.iTunesStore.daemon-notifications", "com.apple.apsd", "com.apple.locationd.synchronous", "com.apple.system.logger", "com.apple.system.notification_center",
    "com.apple.SBUserNotification", "com.apple.MobileInternetSharing",
    // The assertion has its own XPC connection, heartbeat and cancellation.
    // Only the bootstrap port used to establish each connection is shared.
    "com.apple.assetsd.keepDaemonAlive",
    "com.apple.springboard",
};
enum { PRIVILEGED_SERVER = 8, STRICT_LOOKUP = 128, LOOKUP_MODES = 4 };
struct Entry { uint64_t owner; uint32_t pid, euid, egid; Port bootstrap, service; };
/* A private writable page, installed separately from the adapter's RX code. */
static struct Entry *const entries = (struct Entry *)0xfff9f000;
_Static_assert(sizeof(services)/sizeof(*services) * LOOKUP_MODES * sizeof(struct Entry) <= 4096, "cache exceeds private page");
_Static_assert(sizeof(services)/sizeof(*services) == 23, "update lookup_service when services[] changes");

/* Byte-wise prefix match; stops at the first mismatch so it never reads past NUL. */
static inline int match_prefix(const char *s, const char *p) {
    for (; *p; ++s, ++p) {
        if (*s != *p) return 0;
    }
    return 1;
}

/* Exact name-to-slot lookup without reading past NUL. */
static int lookup_service(const char *name) {
    if (!match_prefix(name, "com.apple.")) return -1;
    const char *s = name + 10;
    unsigned idx, off;
    switch ((unsigned char)s[0]) {
    case 's':
        if (s[1] == 'p') { idx = 22; off = 2; break; }
        if (!match_prefix(s + 1, "ystem.")) return -1;
        if (s[7] == 'n') { idx = 18; off = 8; }
        else if (s[7] == 'l') { idx = 17; off = 8; }
        else return -1;
        break;
    case 'S':
        if (s[1] == 'y') { idx = 5; off = 2; }
        else if (s[1] == 'B') { idx = 19; off = 2; }
        else return -1;
        break;
    case 'c':
        if (s[1] == 'o') {
            if (s[2] == 'm') {
                if (!match_prefix(s + 3, "mcenter")) return -1;
                if (!s[10]) return 3;
                if (s[10] != '.') return -1;
                idx = 9; off = 11;
            } else if (s[2] == 'r') {
                idx = 12; off = 3;
            } else {
                return -1;
            }
        } else if (s[1] == 'a') {
            idx = 2; off = 2;
        } else {
            return -1;
        }
        break;
    case 'P': idx = 1; off = 1; break;
    case 'w': idx = 8; off = 1; break;
    case 'C': idx = 0; off = 1; break;
    case 'f': idx = 7; off = 1; break;
    case 'l':
        if (!match_prefix(s + 1, "ocationd.")) return -1;
        if (s[10] == 'r') { idx = 11; off = 11; }
        else if (s[10] == 's') { idx = 16; off = 11; }
        else return -1;
        break;
    case 'm':
        if (s[1] == 'o') { idx = 6; off = 2; }
        else if (s[1] == 'e') { idx = 13; off = 2; }
        else return -1;
        break;
    case 'a':
        if (s[1] == 'p') { idx = 15; off = 2; }
        else if (s[1] == 's') { idx = 21; off = 2; }
        else return -1;
        break;
    case 'M': idx = 20; off = 1; break;
    case 'i':
        if (s[1] == 'o') { idx = 10; off = 2; }
        else if (s[1] == 'T') { idx = 14; off = 2; }
        else return -1;
        break;
    case 'b': idx = 4; off = 1; break;
    default:
        return -1;
    }
    const char *a = s + off, *b = services[idx] + 10 + off;
    for (; *a == *b; ++a, ++b) {
        if (!*a) return (int)idx;
    }
    return -1;
}

/* Darwin ARMv7 passes the 64-bit flags in two consecutive stack words. */
int cached_lookup(Port bp, const char *name, Port *result, int target_pid, const void *instance, uint32_t flags, uint32_t high_flags) {
    if (!name || !result || target_pid || (flags & ~(PRIVILEGED_SERVER | STRICT_LOOKUP)) || high_flags) return original_lookup(bp,name,result,target_pid,instance,flags,high_flags);
    int i = lookup_service(name);
    if (i < 0) return original_lookup(bp,name,result,target_pid,instance,flags,high_flags);
    // Only a successful lookup with identical visibility and privilege rules can populate this slot.
    unsigned mode = !!(flags & PRIVILEGED_SERVER) + 2 * !!(flags & STRICT_LOOKUP);
    struct Entry *e = &entries[(unsigned)i * LOOKUP_MODES + mode];
    uint32_t pid = FN(getpid, int, void)();
    uint32_t thread = FN(pthread_self, uint32_t, void)();
    if (!thread) return original_lookup(bp,name,result,target_pid,instance,flags,high_flags);
    uint64_t token = (uint64_t)pid << 32 | thread;
    for (;;) {
        uint64_t owner = __atomic_load_n(&e->owner, __ATOMIC_RELAXED);
        if (owner == token) return original_lookup(bp,name,result,target_pid,instance,flags,high_flags);
        if ((uint32_t)(owner >> 32) == pid) {
            // The sibling issuing the MIG call must be able to run to completion.
            // thread_switch is not a pthread cancellation point.
            FN(thread_switch, int, Port, int, unsigned)(0, 2, 1);
            continue;
        }
        // A fork can inherit a held lock in this private page.
        if (__atomic_compare_exchange_n(&e->owner, &owner, token, 0, __ATOMIC_ACQUIRE, __ATOMIC_RELAXED)) break;
    }
    Port task = *(Port *)ADDR_mach_task_self_;
    uint32_t uid = FN(geteuid, unsigned, void)(), gid = FN(getegid, unsigned, void)();
    int rc = 0;
    if (e->pid == pid && e->bootstrap == bp && e->euid == uid && e->egid == gid && e->service &&
        FN(mach_port_mod_refs, int, Port, Port, int, int)(task,e->service,0,1) == 0) {
        *result = e->service;
    } else {
        if (e->pid == pid && e->service) FN(mach_port_deallocate, int, Port, Port)(task,e->service);
        e->service = 0;
        rc = original_lookup(bp,name,result,target_pid,instance,flags,high_flags);
        if (rc == 0 && *result && FN(mach_port_mod_refs, int, Port, Port, int, int)(task,*result,0,1) == 0) {
            e->pid = pid; e->bootstrap = bp; e->euid = uid; e->egid = gid; e->service = *result;
        }
    }
    __atomic_store_n(&e->owner, 0, __ATOMIC_RELEASE);
    return rc;
}
