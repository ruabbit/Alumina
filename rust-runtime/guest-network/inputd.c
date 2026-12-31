/* Forward the virtual input device to the stock GraphicsServices event system.
 * The stock media daemon owns its own bootstrap services. */
#include "imports.h"
#include <stdint.h>
#include <stddef.h>
#define FN(n, t, ...) ((t (*)(__VA_ARGS__))(uintptr_t)ADDR_##n)
struct Packet {
    uint32_t kind;
    union {
        struct { float x, y, second_x, second_y; };
        struct { uint32_t modifiers, usage, characters, unmodified; };
    };
};
struct Point { float x, y; };
struct __attribute__((packed, aligned(4))) Event {
    uint32_t type, subtype;
    struct Point location, window_location;
    uint32_t context;
    uint64_t timestamp;
    uint32_t window, flags, sender, extra_size;
};
struct __attribute__((packed, aligned(4))) Path {
    uint8_t path_index, path_identity, path_flags, pad;
    float pressure, radius;
    struct Point location;
    uint32_t window;
#if GS_INPUT_ABI == 6
    uint32_t client_window;  /* Resolved by the receiving UIKit process. */
#endif
};
struct __attribute__((packed, aligned(4))) Hand {
    uint32_t phase;
#if GS_INPUT_ABI == 4
    uint8_t reserved[29], path_count, pad[2];
#else
    uint8_t reserved[30], path_count, pad;
#endif
    struct Path paths[2];
};
_Static_assert(sizeof(struct Event) == 52 && offsetof(struct Event,timestamp) == 28, "GSEvent layout");
_Static_assert(sizeof(struct Path) == (GS_INPUT_ABI == 6 ? 28 : 24), "GSPathInfo stride");
_Static_assert(offsetof(struct Hand, path_count) == (GS_INPUT_ABI == 4 ? 33 : 34) && offsetof(struct Hand, paths[0].location) == 48, "GSHandInfo layout");
static void send_event(struct Event *e, uint32_t type, uint32_t pid) {
    e->type = type;
    e->timestamp = FN(GSCurrentEventTimestamp,uint64_t,void)();
    e->sender = pid;
    FN(GSSendSystemEvent,void,const struct Event *)(e);
}
/* Each word holds one Unicode scalar in little-endian UTF-16. */
static void *key_string(uint32_t word) {
    uint16_t chars[2] = {word, word >> 16};
    return FN(CFStringCreateWithCharacters,void *,void *,const uint16_t *,int)(0,chars,chars[1] ? 2 : !!chars[0]);
}
struct KeyTarget { void *identifier; uint32_t port; };
static uint32_t foreground_port(struct KeyTarget *target) {
    void *app = FN(SBSCopyFrontmostApplicationDisplayIdentifier,void *,void)();
    uint32_t task = *(uint32_t *)ADDR_mach_task_self_, type = 0;
    if (app && target->identifier && FN(CFEqual,int,void *,void *)(app,target->identifier)
        && target->port && !FN(mach_port_type,int,uint32_t,uint32_t,uint32_t *)(task,target->port,&type)
        && (type & (1u<<16))) {
        FN(CFRelease,void,void *)(app);
        return target->port;
    }
    if (target->port) FN(mach_port_deallocate,int,uint32_t,uint32_t)(task,target->port);
    if (target->identifier) FN(CFRelease,void,void *)(target->identifier);
    target->identifier = app;
    target->port = 0;
    char name[512];
    if (app && FN(CFStringGetCString,int,void *,char *,int,uint32_t)(app,name,sizeof(name),0x08000100))
        target->port = FN(GSCopyPurpleNamedPort,uint32_t,const char *)(name);
    return target->port;
}
static void keyboard(const struct Packet *packet, struct KeyTarget *target) {
    void *text = key_string(packet->characters), *base = key_string(packet->unmodified);
    struct Point location = {0};
    void *key = FN(GSEventCreateKeyEvent,void *,uint32_t,struct Point,void *,void *,uint32_t,uint16_t,unsigned,unsigned)(
        packet->kind == 11 ? 10 : 11, location, text, base, packet->modifiers, 0, 0, 1);
    if (key) {
        FN(GSEventSetKeyCode,void,void *,uint16_t)(key,packet->usage);
        const struct Event *record = FN(_GSEventGetGSEventRecord,const struct Event *,void *)(key);
        // Keys belong to the foreground application. SpringBoard handles lock-screen keys.
        uint32_t port = foreground_port(target);
        if (port) {
            FN(GSSendEvent,void,const struct Event *,uint32_t)(record,port);
        } else {
            FN(GSSendSystemEvent,void,const struct Event *)(record);
        }
        FN(CFRelease,void,void *)(key);
    }
    FN(CFRelease,void,void *)(base);
    FN(CFRelease,void,void *)(text);
}
static void publish_thermal_levels(void) {
    static const char *const names[] = {
        "com.apple.system.thermalmitigation.70percenttorch", "com.apple.system.thermalmitigation.70percentbacklight",
        "com.apple.system.thermalmitigation.50percenttorch", "com.apple.system.thermalmitigation.50percentbacklight",
        "com.apple.system.thermalmitigation.disabletorch", "com.apple.system.thermalmitigation.25percentbacklight",
        "com.apple.system.thermalmitigation.disablemapshalo", "com.apple.system.thermalmitigation.appterminate",
        "com.apple.system.thermalmitigation.devicerestart"
    };
    for (unsigned i=0; i<sizeof(names)/sizeof(*names); ++i) {
        int token;
        if (!FN(notify_register_check,int,const char *,int *)(names[i],&token)) {
            // Darwin ARM passes the 64-bit state directly after the token.
            FN(notify_set_state,int,int,uint32_t,uint32_t)(token,(i+1)*10,0);
        }
    }
    FN(notify_post,int,const char *)("com.apple.system.thermalstatus");
}
__attribute__((section(".entry"))) void start(void) {
    // GSCurrentEventTimestamp uses the per-process timebase set up by GSInitialize.
    FN(GSInitialize,void,void)();
    publish_thermal_levels();
    int fd = FN(open,int,const char *,int)("/dev/tlinput",0);
    if (fd < 0) { FN(_exit,void,int)(1); return; }
    unsigned pid = FN(getpid,int,void)();
    struct KeyTarget target = {0};
    for (;;) {
        struct Packet packet;
        int size = FN(read,int,int,void *,unsigned)(fd,&packet,sizeof(packet));
        if (size != 12 && size != sizeof(packet)) {
            FN(usleep,int,unsigned)(10000); continue;
        }
        if (packet.kind < 1 || packet.kind > 12 || (packet.kind > 7 && size != sizeof(packet))) continue;
        if (packet.kind >= 11) { keyboard(&packet,&target); continue; }
        if (packet.kind >= 4 && packet.kind <= 7) {
            const uint32_t buttons[] = {1000,1001,1010,1011};
            struct Event button = {0}; send_event(&button,buttons[packet.kind-4],pid); continue;
        }
        unsigned count = packet.kind >= 8 ? 2 : 1;
        unsigned phase = count == 2 ? packet.kind - 7 : packet.kind;
        if (phase == 1) {
            struct Event resume = {0}; send_event(&resume,100,pid);
            // The display wake notification and first contact go through the
            // same event port. Allow its receiver to handle the wake first.
            FN(ioctl,int,int,unsigned,...)(fd,0x20007401u,0);
        }
        struct {struct Event event; struct Hand hand;} touch = {0};
        struct Point point = {packet.x,packet.y};
        touch.hand.paths[0].location = point;
        if (count == 2) {
            touch.hand.paths[1].location = (struct Point){packet.second_x,packet.second_y};
            point.x = (point.x + packet.second_x) * 0.5f;
            point.y = (point.y + packet.second_y) * 0.5f;
        }
        touch.event.location = touch.event.window_location = point;
        touch.event.extra_size = offsetof(struct Hand, paths) + sizeof(struct Path)*count;
        touch.hand.phase = phase == 3 ? 6 : phase;
        touch.hand.path_count = count;
        for (unsigned i=0; i<count; ++i) {
            touch.hand.paths[i].path_index = i+1;
            touch.hand.paths[i].path_identity = i+2;
            touch.hand.paths[i].path_flags = phase == 3 ? 0 : 3;
        }
        send_event(&touch.event,0x20bb9,pid);
    }
}
void *memset(void *dst, int value, size_t size) {
    volatile unsigned char *out = dst;
    for (size_t i = 0; i < size; ++i) out[i] = (unsigned char)value;
    return dst;
}
