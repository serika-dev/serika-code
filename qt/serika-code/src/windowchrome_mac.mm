#include "windowchrome_mac.h"

#include <QColor>
#include <QWindow>

#import <AppKit/AppKit.h>

void applyMacWindowChrome(QWindow *window, const QColor &background, bool dark)
{
    if (!window)
        return;
    // On macOS a QWindow's id is its NSView.
    NSView *view = reinterpret_cast<NSView *>(window->winId());
    NSWindow *nsWindow = view ? view.window : nil;
    if (!nsWindow)
        return;

    // The title bar keeps its traffic lights, double-click to zoom and drag to move, but draws
    // no title and no background of its own: the window colour below shows through, so it
    // reads as part of the app.
    nsWindow.titlebarAppearsTransparent = YES;
    nsWindow.titleVisibility = NSWindowTitleHidden;
    if (@available(macOS 11.0, *))
        nsWindow.titlebarSeparatorStyle = NSTitlebarSeparatorStyleNone;

    if (background.isValid()) {
        const QColor rgb = background.toRgb();
        nsWindow.backgroundColor = [NSColor colorWithSRGBRed:rgb.redF()
                                                       green:rgb.greenF()
                                                        blue:rgb.blueF()
                                                       alpha:1.0];
    }
    // Traffic lights, sheets and the window's own dialogs follow the app's theme, not the system's.
    nsWindow.appearance = [NSAppearance appearanceNamed:(dark ? NSAppearanceNameDarkAqua : NSAppearanceNameAqua)];
}
