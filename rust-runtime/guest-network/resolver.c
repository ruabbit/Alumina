/* iOS 5 libdnsinfo's packed resolver format and shared_dns_infoSet MIG call.
 * The setting is delivered to configd, so ordinary resolver clients can watch
 * its native change notification. All integers in the payload use network
 * order. */
struct ResolverPacket {
  uint32_t config[11], config_attrs, padding;
  uint32_t attr_type, attr_len, resolver[24], resolver_attrs;
  unsigned char addresses[8 * 36];
};
static int publish_resolvers(Ref array) {
  struct ResolverPacket p;
  unsigned char *raw = (unsigned char *)&p;
  for (unsigned i = 0; i < sizeof(p); i++)
    ((volatile unsigned char *)raw)[i] = 0;
  unsigned offset = 0, count = 0;
  int n = FN(CFArrayGetCount, int, Ref)(array);
  for (int i = 0; i < n && count < 8; i++) {
    Ref name = FN(CFArrayGetValueAtIndex, Ref, Ref, int)(array, i);
    char ip[64];
    if (!FN(CFStringGetCString, int, Ref, char *, int,
            unsigned)(name, ip, sizeof(ip), 0x08000100))
      continue;
    unsigned char *attr = p.addresses + offset, *sa = attr + 8;
    if (FN(inet_pton, int, int, const char *, void *)(2, ip, sa + 4) == 1) {
      sa[0] = 16;
      sa[1] = 2;
    } else if (FN(inet_pton, int, int, const char *, void *)(30, ip, sa + 8) ==
               1) {
      sa[0] = 28;
      sa[1] = 30;
    } else
      continue;
    ((uint32_t *)attr)[0] = __builtin_bswap32(11);
    ((uint32_t *)attr)[1] = __builtin_bswap32(8u + sa[0]);
    offset += 8 + sa[0];
    count++;
  }
  if (!count)
    return 0;
  p.config[0] = __builtin_bswap32(1);
  p.config_attrs = p.attr_len = __builtin_bswap32(8 + 100 + offset);
  p.padding = __builtin_bswap32(8 * (count + 1));
  p.attr_type = __builtin_bswap32(1);
  p.resolver[2] = __builtin_bswap32(count);
  p.resolver_attrs = __builtin_bswap32(offset);
  unsigned bytes = 52 + 8 + 100 + offset;
  unsigned server = FN(_dns_configuration_server_port, unsigned, void)();
  if (!server)
    return 0;
  unsigned reply = FN(mig_get_reply_port, unsigned, void)();
  uint32_t m[32] = {0x80001513, 52,         server, reply,
                    0,          21001,      1,      (uint32_t)(uintptr_t)&p,
                    bytes,      0x01000100, 0,      1,
                    bytes};
  int rc = FN(mach_msg, int, void *, unsigned, unsigned, unsigned, unsigned,
              unsigned, unsigned)(m, 3, 52, sizeof(m), reply, 0, 0);
  FN(mach_port_deallocate, int, unsigned,
     unsigned)(*(unsigned *)OBJ(mach_task_self_), server);
  return !rc && m[5] == 21101 && m[8] == 0;
}
