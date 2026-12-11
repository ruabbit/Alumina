#import <Foundation/Foundation.h>

// Keep the firmware's version, service bundles and image catalog. Only the
// daemon dictionary comes from the set of launch jobs mounted in this guest.
size_t alumina_launch_cache(const uint8_t *original, size_t capacity,
                            const char *const *paths, const uint8_t *const *contents,
                            const size_t *lengths, size_t count, uint8_t *output) {
    @autoreleasepool {
        NSData *source = [NSData dataWithBytesNoCopy:(void *)original length:capacity freeWhenDone:NO];
        id cache = [NSPropertyListSerialization propertyListWithData:source options:NSPropertyListMutableContainers format:NULL error:NULL];
        if (![cache isKindOfClass:NSMutableDictionary.class] || ![cache[@"LaunchDaemons"] isKindOfClass:NSDictionary.class]) return 0;
        NSMutableDictionary *jobs = [NSMutableDictionary dictionaryWithCapacity:count];
        for (size_t i = 0; i < count; i++) {
            NSString *path = [NSString stringWithUTF8String:paths[i]];
            NSData *data = [NSData dataWithBytesNoCopy:(void *)contents[i] length:lengths[i] freeWhenDone:NO];
            id job = [NSPropertyListSerialization propertyListWithData:data options:0 format:NULL error:NULL];
            if (!path || ![job isKindOfClass:NSDictionary.class] || ![job[@"Label"] isKindOfClass:NSString.class]) return 0;
            jobs[path] = job;
        }
        cache[@"LaunchDaemons"] = jobs;
        NSData *result = [NSPropertyListSerialization dataWithPropertyList:cache format:NSPropertyListBinaryFormat_v1_0 options:0 error:NULL];
        if (!result || result.length > capacity) return 0;
        [result getBytes:output length:result.length];
        return result.length;
    }
}
