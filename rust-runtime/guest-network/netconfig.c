/* Publish virtual Wi-Fi (en0) and Cellular (pdp_ip0) addresses through iOS configd.
 * Handles live 1s failover/switchback between en0 and pdp_ip0 so reachability
 * clients (Safari, CFNetwork, SCNetworkReachability) and DNS stay synchronized. */
#include "imports.h"
#include <stdint.h>
typedef void *Ref;
#define FN(n, t, ...) ((t (*)(__VA_ARGS__))(uintptr_t)ADDR_##n)
#define OBJ(n) ((Ref)(uintptr_t)ADDR_##n)
static Ref string(const char *s) {
  return FN(CFStringCreateWithCString, Ref, Ref, const char *,
            unsigned)(0, s, 0x08000100);
}
static void drop(Ref a) {
  if (a)
    FN(CFRelease, void, Ref)(a);
}
static Ref dict(void) {
  return FN(CFDictionaryCreateMutable, Ref, Ref, int, Ref,
            Ref)(0, 0, OBJ(kCFTypeDictionaryKeyCallBacks),
                 OBJ(kCFTypeDictionaryValueCallBacks));
}
static void put(Ref d, const char *k, Ref v) {
  Ref key = string(k);
  FN(CFDictionarySetValue, void, Ref, Ref, Ref)(d, key, v);
  drop(key);
}
static void text(Ref d, const char *k, const char *v) {
  Ref s = string(v);
  put(d, k, s);
  drop(s);
}
static Ref list(const char *s) {
  Ref v = string(s), a = FN(CFArrayCreate, Ref, Ref, Ref *, int,
                            Ref)(0, &v, 1, OBJ(kCFTypeArrayCallBacks));
  drop(v);
  return a;
}
static void texts(Ref d, const char *k, const char *s) {
  Ref a = list(s);
  put(d, k, a);
  drop(a);
}
#ifndef CONFIGD_OWNS_DNS
#include "resolver.c"
#endif
static const char service[] = "A1740000-0000-4000-8000-000000000002";
static const char cell_service[] = "A1740000-0000-4000-8000-000000000003";

static void copy_name(char dst[16], const char *src) {
  int i = 0;
  for (; i < 15 && src[i]; ++i)
    dst[i] = src[i];
  for (; i < 16; ++i)
    dst[i] = 0;
}

/* Returns -1 if interface does not exist, 0 if DOWN, 1 if UP|RUNNING. */
static int probe_iface(int fd, const char *ifname) {
  if (fd < 0)
    return -1;
  struct {
    char name[16];
    unsigned short flags;
    char padding[14];
  } request;
  copy_name(request.name, ifname);
  request.flags = 0;
  if (FN(ioctl, int, int, unsigned, void *)(fd, 0xc0206911, &request) < 0)
    return -1;
  return (request.flags & 0x41) == 0x41 ? 1 : 0;
}

/* Network settings also resolve the active interface through SCPreferences.
 * The restore image has a computer name but no location or network services. */
static void static_address(Ref config) {
  text(config, "ConfigMethod", "Manual");
  texts(config, "Addresses", "10.0.2.15");
  texts(config, "SubnetMasks", "255.255.255.0");
  text(config, "Router", "10.0.2.2");
}

static int install_location(Ref name, Ref iface, Ref order) {
  Ref prefs = FN(SCPreferencesCreate, Ref, Ref, Ref, Ref)(0, name, 0);
  if (!prefs)
    return 0;
  Ref current_key = string("CurrentSet");
  Ref location = FN(SCPreferencesGetValue, Ref, Ref, Ref)(prefs, current_key);
  Ref new_location =
      location ? 0 : string("/Sets/A1740000-0000-4000-8000-000000000001");
  if (!location)
    location = new_location;
  Ref path = string("/NetworkServices/A1740000-0000-4000-8000-000000000002");
  Ref format = string("%@/Network/Service/%@");
  Ref id = string(service);
  Ref link = FN(CFStringCreateWithFormat, Ref, Ref, Ref, Ref, ...)(
      0, 0, format, location, id);
  drop(format);
  Ref config = dict(), ip = dict(), dns = dict(), airport = dict();
  text(config, "UserDefinedName", "Wi-Fi");
  static_address(ip);
  put(config, "Interface", iface);
  put(config, "AirPort", airport);
  put(config, "IPv4", ip);
  put(config, "DNS", dns);
  int ok = 1;
  if (new_location) {
    Ref set = dict(), net = dict(), global = dict();
    text(set, "UserDefinedName", "Automatic");
    put(global, "IPv4", order);
    put(net, "Global", global);
    put(set, "Network", net);
    ok = FN(SCPreferencesPathSetValue, int, Ref, Ref, Ref)(prefs, location,
                                                           set) &&
         FN(SCPreferencesSetValue, int, Ref, Ref, Ref)(prefs, current_key,
                                                       location);
    drop(set);
    drop(net);
    drop(global);
  }
  Ref existing = FN(SCPreferencesPathGetValue, Ref, Ref, Ref)(prefs, path);
  if (existing) {
    // Preserve other service preferences when migrating a DHCP-configured NIC.
    Ref updated =
        FN(CFDictionaryCreateMutableCopy, Ref, Ref, int, Ref)(0, 0, existing);
    put(updated, "IPv4", ip);
    drop(config);
    config = updated;
  }
  if (ok && (!existing || !FN(CFEqual, int, Ref, Ref)(existing, config)))
    ok = FN(SCPreferencesPathSetValue, int, Ref, Ref, Ref)(prefs, path, config);
  Ref existing_link = FN(SCPreferencesPathGetLink, Ref, Ref, Ref)(prefs, link);
  if (ok && !existing_link)
    ok = FN(SCPreferencesPathSetLink, int, Ref, Ref, Ref)(prefs, link, path);
  if (ok)
    ok = FN(SCPreferencesCommitChanges, int, Ref)(prefs) &&
         FN(SCPreferencesApplyChanges, int, Ref)(prefs);
  drop(current_key);
  drop(path);
  drop(new_location);
  drop(config);
  drop(ip);
  drop(dns);
  drop(airport);
  drop(id);
  drop(link);
  drop(prefs);
  return ok;
}

static int sync_key(Ref values, Ref updates, Ref remove, Ref key, Ref wanted,
                    Ref prop) {
  Ref actual = FN(CFDictionaryGetValue, Ref, Ref, Ref)(values, key);
  if (wanted) {
    Ref want = FN(CFDictionaryGetValue, Ref, Ref, Ref)(wanted, prop);
    Ref have =
        actual ? FN(CFDictionaryGetValue, Ref, Ref, Ref)(actual, prop) : 0;
    if (have && FN(CFEqual, int, Ref, Ref)(have, want))
      return 0;
    FN(CFDictionarySetValue, void, Ref, Ref, Ref)(updates, key, wanted);
    return 1;
  } else if (actual) {
    FN(CFArrayAppendValue, void, Ref, Ref)(remove, key);
    return 1;
  }
  return 0;
}

// Monitor both en0 (Wi-Fi) and pdp_ip0 (Cellular) every 1 second and arbitrate
// State:/Network/Global/{IPv4,DNS} cleanly: Wi-Fi wins when up, else Cellular,
// else offline. Leave any foreign primary interface untouched.
static void maintain_link(Ref store, Ref templates, Ref global_wifi,
                          Ref dns_wifi, Ref global_cell, Ref dns_cell,
                          Ref servers) {
  const char *names[12] = {
      "State:/Network/Service/A1740000-0000-4000-8000-000000000002/IPv4",
      "State:/Network/Service/A1740000-0000-4000-8000-000000000002/DNS",
      "State:/Network/Interface/en0/IPv4",
      "State:/Network/Interface/en0/Link",
      "State:/Network/Service/A1740000-0000-4000-8000-000000000003/IPv4",
      "State:/Network/Service/A1740000-0000-4000-8000-000000000003/DNS",
      "State:/Network/Interface/pdp_ip0/IPv4",
      "State:/Network/Interface/pdp_ip0/Link",
      "Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/com.apple.CommCenter",
      "Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/Interface",
      "State:/Network/Global/IPv4",
      "State:/Network/Global/DNS",
  };
  const char *fields[12] = {
      "Addresses",        "ServerAddresses", "Addresses", "Active",
      "Addresses",        "ServerAddresses", "Addresses", "Active",
      "InterfaceName",    "DeviceName",
      "PrimaryInterface", "InterfaceName",
  };
  Ref keys[12], props[12];
  for (int i = 0; i < 12; ++i) {
    keys[i] = string(names[i]);
    props[i] = string(fields[i]);
  }
  Ref watch = FN(CFArrayCreate, Ref, Ref, Ref *, int, Ref)(
      0, keys, 12, OBJ(kCFTypeArrayCallBacks));
  Ref primary = string("PrimaryInterface");
  Ref en0_name = string("en0");
  Ref pdp_name = string("pdp_ip0");
  int fd = FN(socket, int, int, int, int)(2, 2, 0);
#ifndef CONFIGD_OWNS_DNS
  int was_online = -1;
#endif
  int last_mode = -1; // 0=offline, 1=wifi, 2=cellular
  for (;;) {
    FN(sleep, unsigned, unsigned)(1);
    if (fd < 0) {
      fd = FN(socket, int, int, int, int)(2, 2, 0);
      continue;
    }
    int wifi_st = probe_iface(fd, "en0");
    if (wifi_st < 0)
      continue;
    int cell_st = probe_iface(fd, "pdp_ip0");
    int wifi_up = wifi_st == 1;
    int cell_up = cell_st == 1;
    int mode = wifi_up ? 1 : (cell_up ? 2 : 0);

    Ref values =
        FN(SCDynamicStoreCopyMultiple, Ref, Ref, Ref, Ref)(store, watch, 0);
    if (!values)
      continue;
    Ref updates = dict();
    Ref remove = FN(CFArrayCreateMutable, Ref, Ref, int, Ref)(
        0, 0, OBJ(kCFTypeArrayCallBacks));
    Ref global = FN(CFDictionaryGetValue, Ref, Ref, Ref)(values, keys[10]);
    Ref owner =
        global ? FN(CFDictionaryGetValue, Ref, Ref, Ref)(global, primary) : 0;
    int ours = !owner || FN(CFEqual, int, Ref, Ref)(owner, en0_name) ||
               FN(CFEqual, int, Ref, Ref)(owner, pdp_name);
    int changes = 0;
    for (int i = 0; i < 4; ++i) {
      Ref wanted = wifi_up ? FN(CFDictionaryGetValue, Ref, Ref, Ref)(templates,
                                                                     keys[i])
                           : 0;
      changes += sync_key(values, updates, remove, keys[i], wanted, props[i]);
    }
    for (int i = 4; i < 10; ++i) {
      Ref wanted = cell_up ? FN(CFDictionaryGetValue, Ref, Ref, Ref)(templates,
                                                                     keys[i])
                           : 0;
      changes += sync_key(values, updates, remove, keys[i], wanted, props[i]);
    }
    if (ours) {
      Ref want_global =
          wifi_up ? global_wifi : (cell_up ? global_cell : (Ref)0);
      Ref want_dns = wifi_up ? dns_wifi : (cell_up ? dns_cell : (Ref)0);
      changes +=
          sync_key(values, updates, remove, keys[10], want_global, props[10]);
      changes += sync_key(values, updates, remove, keys[11], want_dns, props[11]);
    }
    if (changes &&
        !FN(SCDynamicStoreSetMultiple, int, Ref, Ref, Ref, Ref)(
            store, updates, remove, 0)) {
      drop(updates);
      drop(remove);
      drop(values);
      continue;
    }
#ifndef CONFIGD_OWNS_DNS
    int online = wifi_up || cell_up;
    if (online && ours) {
      int *config = FN(dns_configuration_copy, int *, void)();
      int missing = !config || config[0] <= 0;
      if (config)
        FN(dns_configuration_free, void, void *)(config);
      if ((missing || changes || was_online == 0) && publish_resolvers(servers))
        FN(notify_post, int, const char *)(
            FN(dns_configuration_notify_key, const char *, void)());
    }
    was_online = online;
#endif
    if (changes || mode != last_mode) {
      const char *message =
          mode == 1 ? "Wi-Fi interface active (en0)\n"
                    : (mode == 2 ? "Cellular interface active (pdp_ip0)\n"
                                 : "Network interfaces disconnected\n");
      if (changes) {
        FN(write, int, int, const char *, unsigned)(
            1, message, FN(strlen, unsigned, const char *)(message));
      }
      last_mode = mode;
    }
    drop(updates);
    drop(remove);
    drop(values);
  }
}

__attribute__((section(".entry"))) void start(void) {
  Ref name = string("ARMv7 network interface"), store = 0;
  while (!store) {
    store = FN(SCDynamicStoreCreate, Ref, Ref, Ref, Ref, Ref)(0, name, 0, 0);
    if (!store)
      FN(usleep, int, unsigned)(250000);
  }
  int probe_fd = FN(socket, int, int, int, int)(2, 2, 0);
  int wifi_up = probe_iface(probe_fd, "en0") == 1;
  int cell_st = probe_iface(probe_fd, "pdp_ip0");
  int has_pdp = cell_st >= 0;
  int cell_up = cell_st == 1;
  if (probe_fd >= 0)
    FN(close, int, int)(probe_fd);

  Ref all = dict(), templates = dict();
  Ref ipv4 = dict(), dns = dict(), global = dict(), iface = dict();
  texts(ipv4, "Addresses", "10.0.2.15");
  texts(ipv4, "SubnetMasks", "255.255.255.0");
  text(ipv4, "Router", "10.0.2.2");
  text(ipv4, "InterfaceName", "en0");
  text(ipv4, "ARPResolvedHardwareAddress", "02:00:00:00:02:02");
  text(ipv4, "ARPResolvedIPAddress", "10.0.2.2");
  // IPConfiguration publishes the router identity once the gateway's ARP reply
  // arrives. CaptiveNetworkSupport only ranks an interface as a candidate
  // network when its service carries this signature.
  text(ipv4, "NetworkSignature",
       "IPv4.Router=10.0.2.2;IPv4.RouterHardwareAddress=02:00:00:00:02:02");

  // Cellular point-to-point IPv4 dictionary (disjoint from en0).
  Ref cell_ipv4 = dict(), cell_dns = dict(), global_cell = dict(),
      cell_iface = dict(), cell_comm = dict();
  texts(cell_ipv4, "Addresses", "10.64.0.2");
  texts(cell_ipv4, "SubnetMasks", "255.255.255.255");
  texts(cell_ipv4, "DestAddresses", "10.64.0.1");
  text(cell_ipv4, "Router", "10.64.0.1");
  text(cell_ipv4, "InterfaceName", "pdp_ip0");
  // SystemConfiguration's SCNetworkReachability sets kSCNetworkReachabilityFlagsIsWWAN
  // (0x40000) iff Setup:/Network/Service/<serviceID>/com.apple.CommCenter exists in
  // the DynamicStore snapshot for the service owning pdp_ip0. Omit Available /
  // AllowNetworkAccess (and State:/.../com.apple.CommCenter) so offline on-demand
  // WWAN never falsely reports reachable when cellular is disabled.
  text(cell_comm, "InterfaceName", "pdp_ip0");
  text(cell_iface, "DeviceName", "pdp_ip0");
  text(cell_iface, "Type", "com.apple.CommCenter");
  text(cell_iface, "Hardware", "com.apple.CommCenter");
  text(cell_iface, "UserDefinedName", "Cellular");

  // Read the guest resolver list installed alongside the virtual interface.
  Ref servers = FN(CFArrayCreateMutable, Ref, Ref, int, Ref)(
      0, 0, OBJ(kCFTypeArrayCallBacks));
  char buf[1024];
  int fd = FN(open, int, const char *, int)("/etc/resolv.conf", 0);
  int count =
      fd < 0 ? 0
             : FN(read, int, int, char *, unsigned)(fd, buf, sizeof(buf) - 1);
  if (fd >= 0)
    FN(close, int, int)(fd);
  if (count > 0) {
    buf[count] = 0;
    char *p = buf;
    while (*p) {
      char *line = p;
      while (*p && *p != '\n')
        p++;
      if (*p)
        *p++ = 0;
      if (FN(strncmp, int, const char *, const char *, unsigned)(
              line, "nameserver ", 11) == 0 &&
          line[11]) {
        Ref val = string(line + 11);
        FN(CFArrayAppendValue, void, Ref, Ref)(servers, val);
        drop(val);
      }
    }
  }
  put(dns, "ServerAddresses", servers);
  text(dns, "InterfaceName", "en0");
  text(global, "PrimaryService", service);
  text(global, "PrimaryInterface", "en0");
  text(global, "Router", "10.0.2.2");

  put(cell_dns, "ServerAddresses", servers);
  text(cell_dns, "InterfaceName", "pdp_ip0");
  text(global_cell, "PrimaryService", cell_service);
  text(global_cell, "PrimaryInterface", "pdp_ip0");
  text(global_cell, "Router", "10.64.0.1");

  Ref link = dict();
  put(link, "Active", *(Ref *)OBJ(kCFBooleanTrue));

  // Populate templates used by maintain_link for live failover/switchback.
  put(templates,
      "State:/Network/Service/A1740000-0000-4000-8000-000000000002/IPv4", ipv4);
  put(templates,
      "State:/Network/Service/A1740000-0000-4000-8000-000000000002/DNS", dns);
  put(templates, "State:/Network/Interface/en0/IPv4", ipv4);
  put(templates, "State:/Network/Interface/en0/Link", link);
  put(templates,
      "State:/Network/Service/A1740000-0000-4000-8000-000000000003/IPv4",
      cell_ipv4);
  put(templates,
      "State:/Network/Service/A1740000-0000-4000-8000-000000000003/DNS",
      cell_dns);
  put(templates, "State:/Network/Interface/pdp_ip0/IPv4", cell_ipv4);
  put(templates, "State:/Network/Interface/pdp_ip0/Link", link);
  put(templates,
      "Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/com.apple.CommCenter",
      cell_comm);
  put(templates,
      "Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/Interface",
      cell_iface);

  // Initial active interface publication matches live flags right at boot.
  if (wifi_up) {
    put(all, "State:/Network/Service/A1740000-0000-4000-8000-000000000002/IPv4",
        ipv4);
    put(all, "State:/Network/Service/A1740000-0000-4000-8000-000000000002/DNS",
        dns);
    put(all, "State:/Network/Interface/en0/IPv4", ipv4);
    put(all, "State:/Network/Interface/en0/Link", link);
  }
  if (cell_up) {
    put(all, "State:/Network/Service/A1740000-0000-4000-8000-000000000003/IPv4",
        cell_ipv4);
    put(all, "State:/Network/Service/A1740000-0000-4000-8000-000000000003/DNS",
        cell_dns);
    put(all, "State:/Network/Interface/pdp_ip0/IPv4", cell_ipv4);
    put(all, "State:/Network/Interface/pdp_ip0/Link", link);
    put(all,
        "Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/com.apple.CommCenter",
        cell_comm);
  }
  if (wifi_up) {
    put(all, "State:/Network/Global/IPv4", global);
    put(all, "State:/Network/Global/DNS", dns);
  } else if (cell_up) {
    put(all, "State:/Network/Global/IPv4", global_cell);
    put(all, "State:/Network/Global/DNS", cell_dns);
  }

  text(iface, "DeviceName", "en0");
  text(iface, "Type", "Ethernet");
  text(iface, "Hardware", "AirPort");
  text(iface, "UserDefinedName", "Wi-Fi");
  put(all,
      "Setup:/Network/Service/A1740000-0000-4000-8000-000000000002/Interface",
      iface);
  Ref setup = dict();
  if (has_pdp) {
    Ref order_items[2];
    order_items[0] = string(service);
    order_items[1] = string(cell_service);
    Ref order_arr = FN(CFArrayCreate, Ref, Ref, Ref *, int, Ref)(
        0, order_items, 2, OBJ(kCFTypeArrayCallBacks));
    put(setup, "ServiceOrder", order_arr);
    drop(order_arr);
    drop(order_items[0]);
    drop(order_items[1]);

    put(all,
        "Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/Interface",
        cell_iface);
    put(all, "Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/DNS",
        cell_dns);
    put(all, "Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/IPv4",
        cell_ipv4);
  } else {
    texts(setup, "ServiceOrder", service);
  }
  put(all, "Setup:/Network/Global/IPv4", setup);
  put(all, "Setup:/Network/Service/A1740000-0000-4000-8000-000000000002/DNS",
      dns);
  Ref setup4 = dict();
  static_address(setup4);
  put(all, "Setup:/Network/Service/A1740000-0000-4000-8000-000000000002/IPv4",
      setup4);

  // Wait for configd to finish loading its IP and DNS plug-ins.
  Ref base = string("Setup:");
  for (int i = 0; i < 100; i++) {
    Ref val = FN(SCDynamicStoreCopyValue, Ref, Ref, Ref)(store, base);
    if (val) {
      drop(val);
      break;
    }
    FN(usleep, int, unsigned)(100000);
  }
  drop(base);
  int configured = install_location(name, iface, setup);
  drop(name);
  if (!configured) {
    const char error[] = "Wi-Fi location configuration failed\n";
    FN(write, int, int, const char *, unsigned)(2, error, sizeof(error) - 1);
  } else {
    // SCNetworkInterfaceCopyAll waits for InterfaceNamer after subscribing to
    // configd. Publish completion in the same transaction as the virtual NIC.
    Ref key = string("Plugin:InterfaceNamer");
    Ref previous = FN(SCDynamicStoreCopyValue, Ref, Ref, Ref)(store, key);
    Ref state = previous && FN(CFGetTypeID, unsigned, Ref)(previous) ==
                                FN(CFDictionaryGetTypeID, unsigned, void)()
                    ? FN(CFDictionaryCreateMutableCopy, Ref, Ref, int, Ref)(
                          0, 0, previous)
                    : dict();
    put(state, "*QUIET*", *(Ref *)OBJ(kCFBooleanTrue));
    FN(CFDictionarySetValue, void, Ref, Ref, Ref)(all, key, state);
    drop(state);
    drop(previous);
    drop(key);
  }
  int ok =
      FN(SCDynamicStoreSetMultiple, int, Ref, Ref, Ref, Ref)(store, all, 0, 0);
  const char *msg = ok ? "Network configuration published\n"
                       : "Network configuration failed\n";
  FN(write, int, int, const char *, unsigned)(
      1, msg, FN(strlen, unsigned, const char *)(msg));
  FN(sleep, unsigned, unsigned)(1);
#ifndef CONFIGD_OWNS_DNS
  if (wifi_up || cell_up) {
    int installed = publish_resolvers(servers);
    if (installed)
      FN(notify_post, int, const char *)(
          FN(dns_configuration_notify_key, const char *, void)());
    if (!installed) {
      const char dmsg[] = "DNS configuration unavailable\n";
      FN(write, int, int, const char *, unsigned)(2, dmsg, sizeof(dmsg) - 1);
    }
  }
#endif
  maintain_link(store, templates, global, dns, global_cell, cell_dns, servers);
  drop(servers);
  drop(link);
  drop(setup4);
  drop(setup);
  drop(cell_comm);
  drop(cell_iface);
  drop(global_cell);
  drop(cell_dns);
  drop(cell_ipv4);
  drop(iface);
  drop(global);
  drop(dns);
  drop(ipv4);
  drop(templates);
  drop(all);
  drop(store);
  FN(_exit, void, int)(ok && configured ? 0 : 1);
}

void *memset(void *p, int c, unsigned n) {
  volatile unsigned char *b = p;
  while (n--)
    *b++ = (unsigned char)c;
  return p;
}
