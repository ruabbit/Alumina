#import <AppKit/AppKit.h>
#include <string.h>

// Run a modal open panel on the main thread. The result is a heap copy of the
// file-system representation which the caller releases with free().
char *alumina_choose_path(int directories) {
    @autoreleasepool {
        NSOpenPanel *panel = [NSOpenPanel openPanel];
        panel.canChooseFiles = directories == 0;
        panel.canChooseDirectories = directories != 0;
        panel.allowsMultipleSelection = NO;
        panel.canCreateDirectories = directories != 0;
        panel.prompt = @"Choose";
        if ([panel runModal] != NSModalResponseOK || !panel.URL) return NULL;
        return strdup(panel.URL.path.fileSystemRepresentation);
    }
}
