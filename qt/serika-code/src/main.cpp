#include "ipcclient.h"
#include "windowchrome.h"

#include <QBuffer>
#include <QCommandLineParser>
#include <QDir>
#include <QFile>
#include <QImageReader>
#include <QQuickImageProvider>
#include <QGuiApplication>
#include <QProcess>
#include <QSGRendererInterface>
#include <QIcon>
#include <QPalette>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickStyle>
#include <QQuickWindow>
#include <QWindow>
#include <QTimer>

namespace {

bool argPresent(int argc, char *argv[], const char *flag) {
    for (int i = 1; i < argc; ++i)
        if (qstrcmp(argv[i], flag) == 0)
            return true;
    return false;
}

// Choose the display server before Qt starts, with a fallback, so the app opens on any Linux
// desktop: native Wayland when the session is Wayland (sharp fractional scaling, no XWayland
// blur), X11 otherwise, and the other one if the first plugin cannot start (a missing
// libwayland, an old compositor, SSH with X forwarding).
void pickLinuxPlatform(int argc, char *argv[]) {
#if defined(Q_OS_LINUX) || defined(Q_OS_FREEBSD)
    if (qEnvironmentVariableIsSet("QT_QPA_PLATFORM"))
        return;   // the user's choice wins
    if (argPresent(argc, argv, "--x11") || qEnvironmentVariableIntValue("SERIKA_X11") == 1) {
        qputenv("QT_QPA_PLATFORM", "xcb");
        return;
    }
    const bool wayland = qEnvironmentVariableIsSet("WAYLAND_DISPLAY")
                         || qgetenv("XDG_SESSION_TYPE").compare("wayland", Qt::CaseInsensitive) == 0;
    const bool x11 = qEnvironmentVariableIsSet("DISPLAY");
    if (wayland)
        qputenv("QT_QPA_PLATFORM", x11 ? "wayland;xcb" : "wayland");
    else if (x11)
        qputenv("QT_QPA_PLATFORM", "xcb");
#else
    Q_UNUSED(argc);
    Q_UNUSED(argv);
#endif
}

// GPU drawing is the default. A VM without 3D, a remote desktop, or a broken driver can still
// run the app with the software renderer: --software, SERIKA_SOFTWARE_RENDER=1, or on its own
// after the GPU path fails once (see below).
bool wantsSoftware(int argc, char *argv[]) {
    return argPresent(argc, argv, "--software") || qEnvironmentVariableIntValue("SERIKA_SOFTWARE_RENDER") == 1
           || qgetenv("QT_QUICK_BACKEND") == "software";
}

// Feather icons recolored on the CPU, for the software renderer, which cannot run the
// MultiEffect that tints them on the GPU. Id: "<name>/<r>,<g>,<b>".
class IconProvider : public QQuickImageProvider {
public:
    IconProvider() : QQuickImageProvider(QQuickImageProvider::Image) {}

    QImage requestImage(const QString &id, QSize *size, const QSize &requested) override {
        const QString name = id.section(QLatin1Char('/'), 0, 0);
        const QStringList rgb = id.section(QLatin1Char('/'), 1, 1).split(QLatin1Char(','));
        QFile file(QStringLiteral(":/qt/qml/SerikaCode/icons/%1.svg").arg(name));
        if (name.contains(QLatin1String("..")) || !file.open(QIODevice::ReadOnly))
            return {};
        QByteArray svg = file.readAll();
        if (rgb.size() == 3) {
            const QByteArray color = QColor(rgb[0].toInt(), rgb[1].toInt(), rgb[2].toInt()).name().toLatin1();
            svg.replace("#ffffff", color);
            svg.replace("#FFFFFF", color);
            svg.replace("\"white\"", "\"" + color + "\"");
        }
        QBuffer buffer(&svg);
        buffer.open(QIODevice::ReadOnly);
        QImageReader reader(&buffer, "svg");
        reader.setScaledSize(requested.isValid() && !requested.isEmpty() ? requested : QSize(48, 48));
        const QImage image = reader.read();
        if (size)
            *size = image.size();
        return image;
    }
};

} // namespace

int main(int argc, char *argv[]) {
    pickLinuxPlatform(argc, argv);
    const bool software = wantsSoftware(argc, argv);
    if (software)
        QQuickWindow::setGraphicsApi(QSGRendererInterface::Software);
    QGuiApplication app(argc, argv);
    QGuiApplication::setApplicationName(QStringLiteral("Serika Code"));
    QGuiApplication::setOrganizationName(QStringLiteral("Serika"));
    // Linux desktops match the window to serika-code.desktop (its icon, name and dock pin).
    QGuiApplication::setDesktopFileName(QStringLiteral("serika-code"));
    QIcon icon;
    for (int size : {16, 32, 48, 64, 128, 256})
        icon.addFile(QStringLiteral(":/qt/qml/SerikaCode/app/serika-code-%1.png").arg(size), QSize(size, size));
    QGuiApplication::setWindowIcon(icon);
    QQuickStyle::setStyle(QStringLiteral("Basic"));

    QPalette palette = QGuiApplication::palette();
    palette.setColor(QPalette::Link, QColor(QStringLiteral("#a78bfa")));
    palette.setColor(QPalette::LinkVisited, QColor(QStringLiteral("#a78bfa")));
    QGuiApplication::setPalette(palette);

    QCommandLineParser parser;
    parser.addHelpOption();
    parser.addOption({QStringLiteral("demo"), QStringLiteral("Use sample data instead of the signed-in account.")});
    parser.addOption({QStringLiteral("shot"), QStringLiteral("Save a screenshot to <png> and exit."), QStringLiteral("png")});
    parser.addOption({QStringLiteral("page"), QStringLiteral("Start on login, welcome, app, splash, or error (the start-up screens)."), QStringLiteral("page")});
    parser.addOption({QStringLiteral("popup"), QStringLiteral("Open models, account, chat, settings, account-settings, shortcuts, palette, project, or the project picker: projects, projects-new, projects-clone, projects-clone-error, projects-search."), QStringLiteral("popup")});
    parser.addOption({QStringLiteral("theme"), QStringLiteral("Force dark or light."), QStringLiteral("theme")});
    parser.addOption({QStringLiteral("preset"), QStringLiteral("Theme preset id, for example nord."), QStringLiteral("preset")});
    parser.addOption({QStringLiteral("tab"), QStringLiteral("Settings section to open with --popup settings."), QStringLiteral("tab")});
    parser.addOption({QStringLiteral("panel"), QStringLiteral("Open the side panel on diffs or browser."), QStringLiteral("panel")});
    parser.addOption({QStringLiteral("software"), QStringLiteral("Draw without the GPU (for VMs, remote desktops and broken drivers).")});
    parser.addOption({QStringLiteral("x11"), QStringLiteral("On Linux, use X11 (XWayland) instead of Wayland.")});
    parser.process(app);

    const bool demo = parser.isSet(QStringLiteral("demo"));
    IpcClient ipc(demo);
    QQmlApplicationEngine engine;
    engine.addImageProvider(QStringLiteral("browser"), ipc.browserFrames());
    engine.addImageProvider(QStringLiteral("icon"), new IconProvider);
    engine.rootContext()->setContextProperty(QStringLiteral("ipc"), &ipc);
    engine.rootContext()->setContextProperty(QStringLiteral("startPage"), parser.value(QStringLiteral("page")));
    engine.rootContext()->setContextProperty(QStringLiteral("startPopup"), parser.value(QStringLiteral("popup")));
    engine.rootContext()->setContextProperty(QStringLiteral("forcedTheme"), parser.value(QStringLiteral("theme")));
    engine.rootContext()->setContextProperty(QStringLiteral("startPreset"), parser.value(QStringLiteral("preset")));
    engine.rootContext()->setContextProperty(QStringLiteral("startTab"), parser.value(QStringLiteral("tab")));
    engine.rootContext()->setContextProperty(QStringLiteral("startPanel"), parser.value(QStringLiteral("panel")));
    // Screenshots want the authored window size, not one fitted to this monitor.
    engine.rootContext()->setContextProperty(QStringLiteral("fixedFrame"), parser.isSet(QStringLiteral("shot")));
    WindowChrome chrome;
    engine.rootContext()->setContextProperty(QStringLiteral("winChrome"), &chrome);
    engine.loadFromModule("SerikaCode", "Main");
    if (engine.rootObjects().isEmpty())
        return 1;
    if (auto *window = qobject_cast<QWindow *>(engine.rootObjects().constFirst()))
        chrome.attach(window);
    // The GPU could not draw (no OpenGL/Vulkan/D3D device, or it was lost). Start again with
    // the software renderer instead of leaving a blank or frozen window.
    if (auto *quick = qobject_cast<QQuickWindow *>(engine.rootObjects().constFirst()); quick && !software) {
        QObject::connect(quick, &QQuickWindow::sceneGraphError, &app,
                         [&app](QQuickWindow::SceneGraphError, const QString &message) {
            qWarning("GPU drawing failed (%s); restarting with the software renderer", qPrintable(message));
            QStringList args = QCoreApplication::arguments().mid(1);
            args << QStringLiteral("--software");
            QProcess::startDetached(QCoreApplication::applicationFilePath(), args, QDir::currentPath());
            app.exit(0);
        }, Qt::QueuedConnection);
    }

    if (parser.isSet(QStringLiteral("shot"))) {
        const QString path = parser.value(QStringLiteral("shot"));
        QTimer::singleShot(4500, &app, [&engine, &app, path]() {
            auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().constFirst());
            if (window)
                window->grabWindow().save(path);
            app.quit();
        });
    }
    return app.exec();
}
