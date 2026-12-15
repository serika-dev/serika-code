// Serika Pilot's windows on macOS: kept out of screen captures, on every Space, above
// full-screen apps, and (for the overlay) transparent to the mouse.

#import <AppKit/AppKit.h>

#include <QWindow>

bool pilotPrepareMacWindow(WId id, bool overlay) {
    NSView *view = reinterpret_cast<NSView *>(id);
    NSWindow *window = view.window;
    if (!window)
        return false;
    window.sharingType = NSWindowSharingNone;
    window.collectionBehavior |= NSWindowCollectionBehaviorCanJoinAllSpaces
                                 | NSWindowCollectionBehaviorFullScreenAuxiliary
                                 | NSWindowCollectionBehaviorStationary;
    window.level = NSStatusWindowLevel;
    window.hidesOnDeactivate = NO;
    if (overlay)
        window.ignoresMouseEvents = YES;
    // ScreenCaptureKit on macOS 15 and later captures windows whatever their sharing type, so
    // there the overlay hides for each capture instead.
    if (@available(macOS 15.0, *))
        return false;
    return true;
}
