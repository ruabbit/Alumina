/* Firmware-facing adapter for a virtual controller with no nearby devices.
 * Power belongs to the emulated board. Each manager owns its own discovery
 * timer, and firmware observers receive normal BluetoothManager notifications. */
static const char bt_power_event[] = "dev.armv7.bluetooth.power";
static const char discovery_key[] = "dev.armv7.bluetooth.discovery";
static const char discoverable_key[] = "dev.armv7.bluetooth.discoverable";
static Ref bt_selector(const char *name) {
  return FN(sel_registerName, Ref, const char *)(name);
}
static void bt_notify(Ref manager, Ref notification) {
  FN(objc_msgSend, void, Ref, Ref, Ref)(manager, bt_selector("postNotification:"), notification);
}
static Ref bt_timer(Ref manager) {
  return FN(objc_getAssociatedObject, Ref, Ref, const void *)(manager, discovery_key);
}
static void bt_end_scan(Ref timer, Ref manager, unsigned completed) {
  if (!timer || timer != bt_timer(manager)) return;
  radio(8, 0, completed ? 2 : 0);
  FN(CFRunLoopTimerInvalidate, void, Ref)(timer);
  FN(objc_setAssociatedObject, void, Ref, const void *, Ref, U)(manager, discovery_key, 0, 1);
  bt_notify(manager, *(Ref *)OBJ(BluetoothDiscoveryStateChangedNotification));
  bt_notify(manager, *(Ref *)OBJ(BluetoothDiscoveryStoppedNotification));
}
static void bt_finish_scan(Ref timer, Ref manager) { bt_end_scan(timer, manager, 1); }
static void bt_power_changed(Ref center, Ref manager, Ref name, Ref object, Ref info) {
  (void)center; (void)name; (void)object; (void)info;
  if (!radio(4, 0, 0)) {
    FN(objc_setAssociatedObject, void, Ref, const void *, Ref, U)(manager, discoverable_key, 0, 1);
    bt_end_scan(bt_timer(manager), manager, 0);
  }
  bt_notify(manager, *(Ref *)OBJ(BluetoothPowerChangedNotification));
}
int bt_attach(Ref manager, Ref cmd, Ref retry) {
  (void)cmd; (void)retry;
  Ref event = string(bt_power_event);
  FN(CFNotificationCenterAddObserver, void, Ref, Ref,
     void (*)(Ref, Ref, Ref, Ref, Ref), Ref, Ref, int)(
     notification_center(), manager, bt_power_changed, event, 0, 4);
  release(event);
  return 1;
}
int bt_available(Ref manager, Ref cmd) { (void)manager; (void)cmd; return 1; }
int bt_power_state(Ref manager, Ref cmd) { (void)manager; (void)cmd; return radio(4, 0, 0) ? 2 : 0; }
void bt_set_power(Ref manager, Ref cmd, int enabled) {
  (void)manager; (void)cmd;
  if (!radio(5, 0, !!enabled)) return;
  Ref event = string(bt_power_event);
  FN(CFNotificationCenterPostNotification, void, Ref, Ref, Ref, Ref, int)(notification_center(), event, 0, 0, 1);
  release(event);
}
int bt_scanning(Ref manager, Ref cmd) { (void)cmd; return bt_timer(manager) != 0; }
void bt_set_scanning(Ref manager, Ref cmd, int enabled) {
  (void)cmd;
  Ref timer = bt_timer(manager);
  if (!enabled || !radio(4, 0, 0)) { bt_end_scan(timer, manager, 0); return; }
  if (timer) return;
  struct { int version; Ref info, retain_cb, release_cb, describe_cb; } context = {0, manager, OBJ(CFRetain), OBJ(CFRelease), 0};
  union { double time; U words[2]; } deadline;
  deadline.time = FN(CFAbsoluteTimeGetCurrent, double, void)() + 2.0;
  /* Darwin armv7 passes 64-bit arguments with four-byte alignment. */
  timer = FN(CFRunLoopTimerCreate, Ref, Ref, U, U, U, U, U, int,
             void (*)(Ref,Ref), void *)(0, deadline.words[0], deadline.words[1], 0, 0, 0, 0, bt_finish_scan, &context);
  if (!timer) return;
  FN(objc_setAssociatedObject, void, Ref, const void *, Ref, U)(manager, discovery_key, timer, 1);
  FN(CFRunLoopAddTimer, void, Ref, Ref, Ref)(FN(CFRunLoopGetMain, Ref, void)(), timer, *(Ref *)OBJ(kCFRunLoopCommonModes));
  radio(8, 0, 1);
  release(timer);
  bt_notify(manager, *(Ref *)OBJ(BluetoothDiscoveryStateChangedNotification));
}

void bt_set_discoverable(Ref manager, Ref cmd, int enabled) {
  (void)cmd;
  Ref value = enabled && radio(4, 0, 0) ? *(Ref *)OBJ(kCFBooleanTrue) : 0;
  FN(objc_setAssociatedObject, void, Ref, const void *, Ref, U)(manager, discoverable_key, value, 1);
}
int bt_discoverable(Ref manager, Ref cmd) {
  (void)cmd;
  return radio(4, 0, 0) && FN(objc_getAssociatedObject, Ref, Ref, const void *)(manager, discoverable_key);
}
extern void original_bt_dealloc(Ref manager, Ref cmd);
void bt_dealloc(Ref manager, Ref cmd) {
  Ref event = string(bt_power_event);
  FN(CFNotificationCenterRemoveObserver, void, Ref, Ref, Ref, Ref)(notification_center(), manager, event, 0);
  release(event);
  original_bt_dealloc(manager, cmd);
}
