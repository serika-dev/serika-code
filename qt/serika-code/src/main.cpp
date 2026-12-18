#include "ipcclient.h"
#include "pilot.h"
#include "voice.h"
#include "speech.h"
#include "persona.h"
#include "background.h"
#include "windowchrome.h"

#include <QBuffer>
#include <QCommandLineParser>
#include <QDesktopServices>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QUrl>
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

#ifdef Q_OS_MACOS
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
extern char **environ;
#endif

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

#ifdef Q_OS_MACOS
// What the user's login shell puts on PATH, or empty. Bounded by `timeoutMs`, so a slow or broken
// profile cannot hold up the start for long.
QByteArray loginShellPath(int timeoutMs) {
    QByteArray shell = qgetenv("SHELL");
    const QByteArray name = shell.mid(shell.lastIndexOf('/') + 1);
    const bool known = name == "zsh" || name == "bash" || name == "sh" || name == "ksh" || name == "dash" || name == "fish";
    if (shell.isEmpty() || !known || access(shell.constData(), X_OK) != 0)
        shell = "/bin/zsh";
    static const char marker[] = "__SERIKA_PATH__";
    // fish keeps PATH as a list; "$PATH" would join it with spaces.
    const QByteArray value = shell.endsWith("/fish") ? QByteArray("(string join : $PATH)") : QByteArray("\"$PATH\"");
    QByteArray script = QByteArray("printf '%s%s%s' ") + marker + " " + value + " " + marker;

    int fds[2];
    if (pipe(fds) != 0)
        return {};
    posix_spawn_file_actions_t actions;
    posix_spawn_file_actions_init(&actions);
    posix_spawn_file_actions_addopen(&actions, STDIN_FILENO, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_adddup2(&actions, fds[1], STDOUT_FILENO);
    posix_spawn_file_actions_addopen(&actions, STDERR_FILENO, "/dev/null", O_WRONLY, 0);
    posix_spawn_file_actions_addclose(&actions, fds[0]);
    posix_spawn_file_actions_addclose(&actions, fds[1]);
    posix_spawnattr_t attrs;
    posix_spawnattr_init(&attrs);
#ifdef POSIX_SPAWN_SETSID
    // No controlling terminal, so an interactive shell cannot take over one.
    posix_spawnattr_setflags(&attrs, POSIX_SPAWN_SETSID);
#endif
    char flagLogin[] = "-l";
    char flagInteractive[] = "-i";
    char flagCommand[] = "-c";
    // -i as well: many people set PATH in .zshrc / .bashrc (nvm, pyenv, Homebrew).
    char *argv[] = {shell.data(), flagLogin, flagInteractive, flagCommand, script.data(), nullptr};
    pid_t pid = 0;
    const int spawned = posix_spawn(&pid, shell.constData(), &actions, &attrs, argv, environ);
    posix_spawn_file_actions_destroy(&actions);
    posix_spawnattr_destroy(&attrs);
    close(fds[1]);
    if (spawned != 0) {
        close(fds[0]);
        return {};
    }

    QByteArray out;
    timespec start{};
    clock_gettime(CLOCK_MONOTONIC, &start);
    bool timedOut = false;
    for (;;) {
        timespec now{};
        clock_gettime(CLOCK_MONOTONIC, &now);
        const long elapsed = (now.tv_sec - start.tv_sec) * 1000 + (now.tv_nsec - start.tv_nsec) / 1000000;
        if (elapsed >= timeoutMs) {
            timedOut = true;
            break;
        }
        pollfd pfd{fds[0], POLLIN, 0};
        const int ready = poll(&pfd, 1, int(timeoutMs - elapsed));
        if (ready < 0 && errno == EINTR)
            continue;
        if (ready <= 0) {
            timedOut = ready == 0;
            break;
        }
        char buffer[4096];
        const ssize_t n = read(fds[0], buffer, sizeof buffer);
        if (n <= 0)
            break;
        out.append(buffer, int(n));
    }
    close(fds[0]);
    if (timedOut)
        kill(pid, SIGKILL);
    waitpid(pid, nullptr, 0);

    const int from = out.indexOf(marker);
    const int to = from < 0 ? -1 : out.indexOf(marker, from + int(sizeof marker) - 1);
    if (from < 0 || to < 0)
        return {};
    return out.mid(from + int(sizeof marker) - 1, to - from - int(sizeof marker) + 1).trimmed();
}

// An app opened from Finder or the Dock gets launchd's PATH (/usr/bin:/bin:/usr/sbin:/sbin), so
// git from Homebrew, node, cargo and the like would be missing for the agent and the terminal.
// Take the login shell's PATH instead, plus the usual folders. Runs before Qt starts any thread,
// so changing the environment is safe. Started from a terminal, the PATH is already right.
void adoptLoginPath() {
    if (getppid() != 1 || qEnvironmentVariableIntValue("SERIKA_KEEP_PATH") == 1)
        return;
    QList<QByteArray> merged;
    auto add = [&merged](const QByteArray &dir) {
        if (!dir.isEmpty() && !merged.contains(dir))
            merged.append(dir);
    };
    for (const QByteArray &dir : loginShellPath(3000).split(':'))
        add(dir);
    for (const QByteArray &dir : qgetenv("PATH").split(':'))
        add(dir);
    const QByteArray home = qgetenv("HOME");
    const QList<QByteArray> usual = {QByteArray("/opt/homebrew/bin"), QByteArray("/opt/homebrew/sbin"), QByteArray("/usr/local/bin"),
                                     QByteArray(home + "/.local/bin"), QByteArray(home + "/.cargo/bin")};
    for (const QByteArray &dir : usual) {
        if (!home.isEmpty() && QFileInfo(QString::fromLocal8Bit(dir)).isDir())
            add(dir);
    }
    if (!merged.isEmpty())
        qputenv("PATH", merged.join(':'));
}
#endif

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

// The folder to open the app in: a folder given on the command line (`serika desktop`, a file
// manager's "Open with"), as a path or a file:// URL.
QString folderArgument(const QStringList &arguments) {
    for (const QString &argument : arguments) {
        const QString path = argument.startsWith(QLatin1String("file:")) ? QUrl(argument).toLocalFile() : argument;
        const QFileInfo info(path);
        if (!path.isEmpty() && info.isDir())
            return info.absoluteFilePath();
    }
    return {};
}

} // namespace

int main(int argc, char *argv[]) {
#ifdef Q_OS_MACOS
    adoptLoginPath();
#endif
    pickLinuxPlatform(argc, argv);
    const bool software = wantsSoftware(argc, argv);
    if (software)
        QQuickWindow::setGraphicsApi(QSGRendererInterface::Software);
    QGuiApplication app(argc, argv);
    QGuiApplication::setApplicationName(QStringLiteral("Serika Code"));
    QGuiApplication::setOrganizationName(QStringLiteral("Serika"));
    // Linux desktops match the window to serika-code.desktop (its icon, name and dock pin).
    QGuiApplication::setDesktopFileName(QStringLiteral("serika-code"));
#ifndef Q_OS_MACOS
    // macOS takes the Dock icon from the bundle (serika-code.icns), at every size.
    QIcon icon;
    for (int size : {16, 32, 48, 64, 128, 256})
        icon.addFile(QStringLiteral(":/qt/qml/SerikaCode/app/serika-code-%1.png").arg(size), QSize(size, size));
    QGuiApplication::setWindowIcon(icon);
#endif
    WindowChrome chrome;
#if defined(Q_OS_UNIX) && !defined(Q_OS_MACOS)
    // Some views build links as "file:///" + path, which on Linux gives "file:////home/...".
    QDesktopServices::setUrlHandler(QStringLiteral("file"), &chrome, "openFileUrl");
#endif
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
    parser.addPositionalArgument(QStringLiteral("folder"), QStringLiteral("Project folder to open."), QStringLiteral("[folder]"));
    parser.process(app);

    // serika ipc starts in the current folder and opens it when it is a project.
    const QString folder = folderArgument(parser.positionalArguments());
    if (!folder.isEmpty())
        QDir::setCurrent(folder);
#ifdef Q_OS_MACOS
    // Finder and the Dock start apps in "/". Use the home folder, as the other systems do.
    else if (QDir::currentPath() == QLatin1String("/"))
        QDir::setCurrent(QDir::homePath());
#endif

    const bool demo = parser.isSet(QStringLiteral("demo"));
    // Serika is already running in the background: bring that one forward instead.
    if (!demo && !parser.isSet(QStringLiteral("shot")) && BackgroundController::handOffToRunning())
        return 0;
    IpcClient ipc(demo);
    PilotController pilot(&ipc);
    VoiceController voice(&ipc, &pilot);
    SpeechController speech(&ipc);
    PersonaController personas(&ipc);
    voice.setSpeech(&speech);
    // Talking (mic, push to talk, "Hey Serika") stops Serika speaking.
    QObject::connect(&voice, &VoiceController::talkStarted, &speech, &SpeechController::stop);
    // Running in the background (tray): its tooltip says when the microphone listens, its menu
    // turns "Hey Serika" on and off, and a chat request said while hidden opens the window
    // unless the answer will be spoken.
    BackgroundController background(&ipc);
    auto syncTray = [&background, &voice]() {
        background.setWakeChecked(voice.wakeEnabled());
        background.setStatus(voice.calling() ? QObject::tr("Serika Code — on a call (Fish Audio)")
                             : voice.wakeArmed() ? QObject::tr("Serika Code — listening for “Hey Serika”")
                             : voice.listening() ? QObject::tr("Serika Code — listening")
                                                 : QObject::tr("Serika Code"));
    };
    QObject::connect(&voice, &VoiceController::stateChanged, &background, syncTray);
    QObject::connect(&voice, &VoiceController::settingsChanged, &background, syncTray);
    QObject::connect(&background, &BackgroundController::wakeToggled, &ipc, [&ipc](bool on) { ipc.setUi(QStringLiteral("voiceWake"), on); });
    QObject::connect(&voice, &VoiceController::wakeRequest, &background, [&background, &speech](bool computer) {
        if (background.hidden() && !computer && !speech.enabled())
            background.show();
    });
    QQmlApplicationEngine engine;
    engine.addImageProvider(QStringLiteral("browser"), ipc.browserFrames());
    engine.addImageProvider(QStringLiteral("icon"), new IconProvider);
    engine.rootContext()->setContextProperty(QStringLiteral("ipc"), &ipc);
    engine.rootContext()->setContextProperty(QStringLiteral("pilot"), &pilot);
    engine.rootContext()->setContextProperty(QStringLiteral("voice"), &voice);
    engine.rootContext()->setContextProperty(QStringLiteral("speech"), &speech);
    engine.rootContext()->setContextProperty(QStringLiteral("personas"), &personas);
    engine.rootContext()->setContextProperty(QStringLiteral("keepAlive"), &background);
    engine.rootContext()->setContextProperty(QStringLiteral("startPage"), parser.value(QStringLiteral("page")));
    engine.rootContext()->setContextProperty(QStringLiteral("startPopup"), parser.value(QStringLiteral("popup")));
    engine.rootContext()->setContextProperty(QStringLiteral("forcedTheme"), parser.value(QStringLiteral("theme")));
    engine.rootContext()->setContextProperty(QStringLiteral("startPreset"), parser.value(QStringLiteral("preset")));
    engine.rootContext()->setContextProperty(QStringLiteral("startTab"), parser.value(QStringLiteral("tab")));
    engine.rootContext()->setContextProperty(QStringLiteral("startScroll"), qEnvironmentVariableIntValue("SERIKA_SHOT_SCROLL"));
    engine.rootContext()->setContextProperty(QStringLiteral("startPanel"), parser.value(QStringLiteral("panel")));
    // Screenshots want the authored window size, not one fitted to this monitor.
    engine.rootContext()->setContextProperty(QStringLiteral("fixedFrame"), parser.isSet(QStringLiteral("shot")));
    engine.rootContext()->setContextProperty(QStringLiteral("winChrome"), &chrome);
    engine.loadFromModule("SerikaCode", "Main");
    if (engine.rootObjects().isEmpty())
        return 1;
    if (auto *window = qobject_cast<QWindow *>(engine.rootObjects().constFirst())) {
        chrome.attach(window);
        background.attach(window);
    }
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
