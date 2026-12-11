#import <CoreLocation/CoreLocation.h>
#import <CoreWLAN/CoreWLAN.h>
#import <Foundation/Foundation.h>
#include <stdlib.h>

// Invoked only by the Network menu on the main thread.
void armv7_request_wifi_access(void) {
  static CLLocationManager *manager;
  if (!manager)
    manager = [[CLLocationManager alloc] init];
  if (manager.authorizationStatus == kCLAuthorizationStatusNotDetermined)
    [manager requestWhenInUseAuthorization];
}

// The caller owns the JSON string. No association or permission prompt is
// issued.
char *armv7_wifi_snapshot(void) {
  @autoreleasepool {
    CLAuthorizationStatus status =
        [[CLLocationManager alloc] init].authorizationStatus;
    if (status != kCLAuthorizationStatusAuthorizedAlways)
      return NULL;
    CWInterface *interface = CWWiFiClient.sharedWiFiClient.interface;
    BOOL active = interface && interface.powerOn;
    NSString *current = active ? interface.ssid : nil;
    NSMutableDictionary *levels = [NSMutableDictionary dictionary];
    NSSet<CWNetwork *> *networks = nil;
    if (active)
      networks = [interface scanForNetworksWithName:nil error:NULL]
                     ?: interface.cachedScanResults;
    for (CWNetwork *network in networks) {
      NSString *name = network.ssid;
      if (!name.length)
        continue;
      NSNumber *level = @(network.rssiValue);
      if (!levels[name] ||
          level.integerValue > [levels[name][@"rssi"] integerValue])
        levels[name] = @{
          @"rssi" : level,
          @"bssid" : network.bssid ?: @"",
          @"channel" : @(network.wlanChannel.channelNumber)
        };
    }
    if (current.length)
      levels[current] = @{
        @"rssi" : @(interface.rssiValue),
        @"bssid" : interface.bssid ?: @"",
        @"channel" : @(interface.wlanChannel.channelNumber)
      };
    NSDictionary *result =
        @{@"current" : current ?: [NSNull null], @"networks" : levels};
    NSData *json = [NSJSONSerialization dataWithJSONObject:result
                                                   options:0
                                                     error:NULL];
    return json ? strndup(json.bytes, json.length) : NULL;
  }
}
