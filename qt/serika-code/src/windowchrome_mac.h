#pragma once

#include <QtGlobal>

#ifdef Q_OS_MACOS
class QColor;
class QWindow;

// Give the native window a transparent title bar in `background`, with the traffic lights drawn
// for a light or dark window. Safe to call again whenever the window or the theme changes.
void applyMacWindowChrome(QWindow *window, const QColor &background, bool dark);
#endif
