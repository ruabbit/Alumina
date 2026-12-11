/* iOS 5 user-space adapter for the virtual radio. Network objects and callbacks
 * use the firmware's own CoreFoundation and MobileWiFi implementations. */
#include "imports.h"
#include <stdint.h>
typedef void *Ref;
typedef unsigned U;
#define FN(name, result, ...) ((result (*)(__VA_ARGS__))(uintptr_t)ADDR_##name)
#define OBJ(name) ((Ref)(uintptr_t)ADDR_##name)
#define retain(obj) FN(CFRetain, Ref, Ref)(obj)
#define release(obj) FN(CFRelease, void, Ref)(obj)
void *memset(void *p, int c, unsigned n) {
  volatile unsigned char *out = p;
  for (unsigned i = 0; i < n; i++)
    out[i] = (unsigned char)c;
  return p;
}
struct Network {
  char ssid[33];
  signed char rssi;
  char bssid[18];
  unsigned char channel;
};
struct Snapshot {
  unsigned count;
  int current;
  struct Network rows[64];
};
static int radio(U op, void *p, U n) {
  register U r0 asm("r0") = op;
  register void *r1 asm("r1") = p;
  register U r2 asm("r2") = n;
  register U ip asm("r12") = 0x7d000010;
  asm volatile("svc #0x80"
               : "+r"(r0)
               : "r"(r1), "r"(r2), "r"(ip)
               : "memory", "cc");
  return r0;
}
static Ref string(const char *s) {
  return FN(CFStringCreateWithCString, Ref, Ref, const char *, U)(0, s,
                                                                  0x08000100);
}
static Ref array(void) {
  return FN(CFArrayCreateMutable, Ref, Ref, int,
            Ref)(0, 0, OBJ(kCFTypeArrayCallBacks));
}
static void append(Ref a, Ref v) {
  FN(CFArrayAppendValue, void, Ref, Ref)(a, v);
}
static Ref dict(void) {
  return FN(CFDictionaryCreateMutable, Ref, Ref, int, Ref,
            Ref)(0, 0, OBJ(kCFTypeDictionaryKeyCallBacks),
                 OBJ(kCFTypeDictionaryValueCallBacks));
}
static void field(Ref d, const char *key, Ref value) {
  Ref k = string(key);
  FN(CFDictionarySetValue, void, Ref, Ref, Ref)(d, k, value);
  release(k);
}
static Ref data(const void *p, U n) {
  return FN(CFDataCreate, Ref, Ref, const void *, int)(0, p, n);
}
static U length(const char *s) {
  U i = 0;
  while (s[i])
    i++;
  return i;
}
static Ref scaled_strength(int rssi) {
  float scaled = FN(_WiFiScaleRSSI, float, int)(rssi);
  return FN(CFNumberCreate, Ref, Ref, int, const void *)(0, 5, &scaled);
}
static Ref network(struct Network *n) {
  Ref record = dict(), ssid = string(n->ssid),
      bytes = data(n->ssid, length(n->ssid));
  int rssi = n->rssi;
  Ref level = FN(CFNumberCreate, Ref, Ref, int, const void *)(0, 3, &rssi);
  field(record, "SSID_STR", ssid);
  field(record, "SSID", bytes);
  field(record, "RSSI", level);
  Ref strength = scaled_strength(rssi);
  FN(CFDictionarySetValue, void, Ref, Ref, Ref)(record, *(Ref *)OBJ(kWiFiScaledRSSIKey), strength);
  release(strength);
  unsigned hash = 2166136261u;
  for (const unsigned char *p = (const unsigned char *)n->ssid; *p; p++)
    hash = (hash ^ *p) * 16777619u;
  char mac[] = "02:00:00:00:00:00";
  const char digits[] = "0123456789abcdef";
  for (int i = 0; i < 4; i++) {
    unsigned byte = hash >> (8 * i);
    int pos = 6 + 3 * i;
    mac[pos] = digits[(byte >> 4) & 15];
    mac[pos + 1] = digits[byte & 15];
  }
  Ref bssid = string(n->bssid[0] ? n->bssid : mac);
  field(record, "BSSID", bssid);
  release(bssid);
  int channel = n->channel, mode = 1;
  Ref ch = FN(CFNumberCreate, Ref, Ref, int, const void *)(0, 3, &channel),
      ap = FN(CFNumberCreate, Ref, Ref, int, const void *)(0, 3, &mode);
  field(record, "CHANNEL", ch);
  field(record, "AP_MODE", ap);
  release(ch);
  release(ap);
  Ref result = FN(WiFiNetworkCreate, Ref, Ref, Ref)(0, record);
  release(ssid);
  release(bytes);
  release(level);
  release(record);
  return result;
}
static Ref notification_center(void) {
  return FN(CFNotificationCenterGetDarwinNotifyCenter, Ref, void)();
}
static const char power_notification[] = "dev.armv7.wifi.power";
static void power_event(Ref center, Ref dev, Ref name, Ref object, Ref info) {
  (void)center; (void)name; (void)object; (void)info;
  retain(dev);
  FN(_WiFiDeviceClientDispatchPowerEvent, void, Ref)(dev);
  FN(_WiFiDeviceClientDispatchLinkEvent, void, Ref)(dev);
  release(dev);
}
// Stock enumeration and the synthetic fallback both construct clients here.
extern Ref original_device_create(Ref allocator, U server, Ref name);
Ref wifi_create_device(Ref allocator, U server, Ref name) {
  Ref dev = original_device_create(allocator, server, name);
  if (dev) {
    Ref event = string(power_notification);
    FN(CFNotificationCenterAddObserver, void, Ref, Ref,
       void (*)(Ref, Ref, Ref, Ref, Ref), Ref, Ref, int)(
         notification_center(), dev, power_event, event, 0, 4);
    release(event);
  }
  return dev;
}
extern void original_device_release(Ref dev);
void wifi_release_device(Ref dev) {
  Ref name = string(power_notification);
  FN(CFNotificationCenterRemoveObserver, void, Ref, Ref, Ref, Ref)(
      notification_center(), dev, name, 0);
  release(name);
  original_device_release(dev);
}
static Ref device(Ref manager) {
  // The actual manager owns a device dictionary keyed by interface name.
  Ref name = string("en0");
  Ref devices = ((Ref *)manager)[7];
  Ref dev =
      devices ? FN(CFDictionaryGetValue, Ref, Ref, Ref)(devices, name) : 0;
  if (!dev && devices) {
    U server = FN(__WiFiManagerClientGetServerPort, U, Ref)(manager);
    if (server) {
      dev = FN(_WiFiDeviceClientCreate, Ref, Ref, U, Ref)(0, server, name);
      if (dev) {
        FN(CFDictionarySetValue, void, Ref, Ref, Ref)(devices, name, dev);
        release(dev);
      }
    }
  }
  release(name);
  return dev;
}
Ref wifi_devices(Ref manager) {
  Ref out = array(), dev = device(manager);
  if (dev)
    append(out, dev);
  return out;
}
Ref wifi_device(Ref manager, Ref name) {
  Ref end = string("en0");
  int same = name && FN(CFEqual, int, Ref, Ref)(name, end);
  release(end);
  return same ? device(manager) : 0;
}
unsigned wifi_power(Ref obj) {
  (void)obj;
  return radio(2, 0, 0);
}
void set_wifi_power(Ref obj, unsigned on) {
  (void)obj;
  unsigned value = on != 0;
  if (radio(2, 0, 0) == (int)value)
    return;
  radio(3, 0, value);
  Ref name = string(power_notification);
  FN(CFNotificationCenterPostNotification, void, Ref, Ref, Ref, Ref, int)(
      notification_center(), name, 0, 0, 1);
  release(name);
}
Ref wifi_current(Ref dev) {
  (void)dev;
  struct Snapshot s;
  if (radio(1, &s, sizeof(s)) || s.current < 0 ||
      (unsigned)s.current >= s.count)
    return 0;
  return network(&s.rows[s.current]);
}
extern Ref original_device_property(Ref dev, Ref key);
Ref wifi_device_property(Ref dev, Ref key) {
  if (!key || !FN(CFEqual, int, Ref, Ref)(key, *(Ref *)OBJ(kWiFiScaledRSSIKey)))
    return original_device_property(dev, key);
  struct Snapshot s;
  if (radio(1, &s, sizeof(s)) || s.current < 0 || (unsigned)s.current >= s.count)
    return 0;
  return scaled_strength(s.rows[s.current].rssi);
}
Ref wifi_info(Ref name) {
  Ref en = string("en0");
  int same = name && FN(CFEqual, int, Ref, Ref)(name, en);
  release(en);
  if (!same)
    return 0;
  struct Snapshot s;
  if (radio(1, &s, sizeof(s)) || s.current < 0 ||
      (unsigned)s.current >= s.count)
    return 0;
  Ref d = dict(), ssid = string(s.rows[s.current].ssid),
      bytes = data(s.rows[s.current].ssid, length(s.rows[s.current].ssid));
  Ref bssid = string(s.rows[s.current].bssid);
  field(d, "BSSID", bssid);
  release(bssid);
  field(d, "SSID", ssid);
  field(d, "SSIDDATA", bytes);
  release(ssid);
  release(bytes);
  return d;
}
Ref wifi_interfaces(void) {
  Ref a = array(), en = string("en0");
  append(a, en);
  release(en);
  return a;
}
struct Scan {
  Ref dev, items, source;
  void (*callback)(Ref, Ref, int, void *);
  void *context;
};
static void finish_scan(void *arg) {
  struct Scan *s = arg;
  FN(CFRunLoopSourceInvalidate, void, Ref)(s->source);
  release(s->source);
  s->callback(s->dev, s->items, 0, s->context);
  release(s->items);
  release(s->dev);
  FN(free, void, void *)(s);
}
int wifi_scan(Ref dev, Ref options, void (*callback)(Ref, Ref, int, void *),
              void *context) {
  (void)options;
  if (!dev || !callback)
    return 22;
  struct Snapshot snapshot;
  if (radio(1, &snapshot, sizeof(snapshot)))
    return 5;
  struct Scan *s = FN(calloc, void *, U, U)(1, sizeof(*s));
  if (!s)
    return 12;
  s->dev = retain(dev);
  s->callback = callback;
  s->context = context;
  s->items = array();
  for (U i = 0; i < snapshot.count; i++) {
    Ref n = network(&snapshot.rows[i]);
    if (n) {
      append(s->items, n);
      release(n);
    }
  }
  struct {
    int version;
    void *info;
    void *unused[7];
    void (*perform)(void *);
  } run = {0, s, {0}, finish_scan};
  s->source = FN(CFRunLoopSourceCreate, Ref, Ref, int, void *)(0, 0, &run);
  if (!s->source) {
    release(s->items);
    release(s->dev);
    FN(free, void, void *)(s);
    return 12;
  }
  Ref loop = FN(CFRunLoopGetMain, Ref, void)();
  FN(CFRunLoopAddSource, void, Ref, Ref,
     Ref)(loop, s->source, *(Ref *)OBJ(kCFRunLoopCommonModes));
  FN(CFRunLoopSourceSignal, void, Ref)(s->source);
  FN(CFRunLoopWakeUp, void, Ref)(loop);
  return 0;
}
Ref carrier_status(void) {
  return *(Ref *)OBJ(kCTRegistrationStatusRegisteredHome);
}
Ref carrier_name(Ref allocator) {
  return FN(CFStringCreateWithCString, Ref, Ref, const char *,
            U)(allocator, "SimNet", 0x08000100);
}
void carrier_signal(int *rssi, int *raw, int *bars) {
  if (rssi)
    *rssi = -70;
  if (raw)
    *raw = 70;
  if (bars)
    *bars = 4;
}
unsigned carrier_attached(void) { return 1; }

// SimNet has no provisioned equipment identifiers. The stock CommCenter
// returns the POSIX domain and Darwin ENOTSUP with no dictionary on this board.
// The USB modem profile continues to query CommCenter directly.
struct CTStatus { int domain, error; };
void carrier_equipment(struct CTStatus *status, Ref connection, Ref *result) {
  status->domain = 1;
  status->error = 22;
  if (connection && result) {
    *result = 0;
    status->error = 45;
  }
}

void carrier_firmware(struct CTStatus *status, Ref connection, Ref *result) {
  status->domain = 1;
  status->error = 22;
  if (!connection || !result) return;
  char version[32];
  *result = radio(9, version, sizeof(version)) == 0 ? string(version) : 0;
  if (*result) {
    status->domain = 0;
    status->error = 0;
  } else {
    status->error = 12;
  }
}

#include "bluetooth.c"
