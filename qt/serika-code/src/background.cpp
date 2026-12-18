#include "background.h"
#include "ipcclient.h"

#include <QCoreApplication>
#include <QGuiApplication>
#include <QLocalServer>
#include <QLocalSocket>
#include <QWindow>

#ifdef Q_OS_WIN
#include <windows.h>
#include <shellapi.h>
#endif

namespace {
QString socketName() {
    // One per user: another account on the same computer runs its own Serika.
    return QStringLiteral("serika-code-") + qEnvironmentVariable("USERNAME", qEnvironmentVariable("USER", QStringLiteral("user")));
}

#ifdef Q_OS_WIN
constexpr UINT kTrayMessage = WM_APP + 0x51;
constexpr UINT kTrayId = 1;
enum : UINT { kOpen = 1, kWake = 2, kQuit = 3 };
BackgroundController *g_owner = nullptr;
UINT g_taskbarCreated = 0;

LRESULT CALLBACK trayProc(HWND hwnd, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == kTrayMessage && g_owner) {
        g_owner->trayEvent(static_cast<unsigned int>(LOWORD(lParam)));
        return 0;
    }
    // Explorer restarted: the icon has to be added again.
    if (g_taskbarCreated && message == g_taskbarCreated && g_owner) {
        g_owner->trayRecreate();
        return 0;
    }
    return DefWindowProcW(hwnd, message, wParam, lParam);
}

void copyTip(wchar_t *dest, size_t size, const QString &text) {
    const std::wstring w = text.left(int(size) - 1).toStdWString();
    wcsncpy_s(dest, size, w.c_str(), _TRUNCATE);
}
#endif
} // namespace

BackgroundController::BackgroundController(IpcClient *ipc, QObject *parent) : QObject(parent), m_ipc(ipc) {
    connect(ipc, &IpcClient::uiChanged, this, [this]() {
        emit enabledChanged();
        sync();
    });
#ifdef Q_OS_WIN
    g_owner = this;
    g_taskbarCreated = RegisterWindowMessageW(L"TaskbarCreated");
    WNDCLASSW wc{};
    wc.lpfnWndProc = trayProc;
    wc.hInstance = GetModuleHandleW(nullptr);
    wc.lpszClassName = L"SerikaCodeTray";
    RegisterClassW(&wc);
    // A hidden top-level window (not message-only, so it hears "TaskbarCreated").
    m_hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, L"SerikaCodeTray", L"Serika Code", WS_POPUP, 0, 0, 0, 0, nullptr, nullptr,
                             GetModuleHandleW(nullptr), nullptr);
#endif
    sync();
}

BackgroundController::~BackgroundController() {
    trayRemove();
#ifdef Q_OS_WIN
    if (m_hwnd)
        DestroyWindow(static_cast<HWND>(m_hwnd));
    g_owner = nullptr;
#endif
}

bool BackgroundController::handOffToRunning() {
    QLocalSocket socket;
    socket.connectToServer(socketName());
    if (!socket.waitForConnected(400))
        return false;
    socket.write("show\n");
    socket.flush();
    socket.waitForBytesWritten(400);
    socket.disconnectFromServer();
    return true;
}

void BackgroundController::attach(QWindow *window) { m_window = window; }

bool BackgroundController::enabled() const { return m_ipc->ui().value(QStringLiteral("runInBackground")).toBool(); }

bool BackgroundController::trayAvailable() const {
#ifdef Q_OS_WIN
    return m_hwnd != nullptr;
#else
    return false;
#endif
}

void BackgroundController::sync() {
    if (enabled())
        listen();
    else if (m_server) {
        m_server->close();
        m_server->deleteLater();
        m_server = nullptr;
    }
    // The icon stays while the setting is on, so you can see Serika is still there.
    if (enabled())
        trayAdd();
    else if (!m_hidden)
        trayRemove();
}

void BackgroundController::listen() {
    if (m_server)
        return;
    m_server = new QLocalServer(this);
    m_server->setSocketOptions(QLocalServer::UserAccessOption);
    if (!m_server->listen(socketName())) {
        // A stale socket from a crash (Unix); a live one belongs to another Serika.
        QLocalServer::removeServer(socketName());
        if (!m_server->listen(socketName())) {
            m_server->deleteLater();
            m_server = nullptr;
            return;
        }
    }
    connect(m_server, &QLocalServer::newConnection, this, [this]() {
        while (QLocalSocket *client = m_server->nextPendingConnection()) {
            connect(client, &QLocalSocket::readyRead, this, [this, client]() {
                if (client->readAll().startsWith("show"))
                    show();
                client->disconnectFromServer();
            });
            connect(client, &QLocalSocket::disconnected, client, &QObject::deleteLater);
        }
    });
}

bool BackgroundController::closeToBackground() {
    if (!enabled() || !m_window)
        return false;
#ifdef Q_OS_WIN
    if (trayAvailable()) {
        trayAdd();
        QGuiApplication::setQuitOnLastWindowClosed(false);
        m_window->hide();
        m_hidden = true;
        emit hiddenChanged();
        if (!m_toldOnce && m_trayShown) {
            // Once: say where Serika went.
            m_toldOnce = true;
            NOTIFYICONDATAW nid{};
            nid.cbSize = sizeof(nid);
            nid.hWnd = static_cast<HWND>(m_hwnd);
            nid.uID = kTrayId;
            nid.uFlags = NIF_INFO;
            nid.dwInfoFlags = NIIF_NONE;
            copyTip(nid.szInfoTitle, ARRAYSIZE(nid.szInfoTitle), tr("Serika Code is still running"));
            copyTip(nid.szInfo, ARRAYSIZE(nid.szInfo), tr("Click the icon to open it again, or right-click to quit."));
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
        return true;
    }
#endif
    // No tray here: stay reachable in the taskbar or Dock.
    m_window->showMinimized();
    return true;
}

void BackgroundController::show() {
    if (!m_window)
        return;
    m_window->show();
    m_window->raise();
    m_window->requestActivate();
    QGuiApplication::setQuitOnLastWindowClosed(true);
    if (m_hidden) {
        m_hidden = false;
        emit hiddenChanged();
    }
    if (!enabled())
        trayRemove();
}

void BackgroundController::quit() {
    trayRemove();
    QCoreApplication::quit();
}

void BackgroundController::setStatus(const QString &text) {
    if (m_status == text)
        return;
    m_status = text;
    trayTip();
}

void BackgroundController::trayAdd() {
#ifdef Q_OS_WIN
    if (!m_hwnd || m_trayShown)
        return;
    NOTIFYICONDATAW nid{};
    nid.cbSize = sizeof(nid);
    nid.hWnd = static_cast<HWND>(m_hwnd);
    nid.uID = kTrayId;
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = kTrayMessage;
    nid.hIcon = static_cast<HICON>(LoadImageW(GetModuleHandleW(nullptr), L"IDI_ICON1", IMAGE_ICON, GetSystemMetrics(SM_CXSMICON),
                                              GetSystemMetrics(SM_CYSMICON), LR_DEFAULTCOLOR));
    if (!nid.hIcon)
        nid.hIcon = LoadIconW(nullptr, reinterpret_cast<LPCWSTR>(IDI_APPLICATION));
    copyTip(nid.szTip, ARRAYSIZE(nid.szTip), m_status.isEmpty() ? QStringLiteral("Serika Code") : m_status);
    m_trayShown = Shell_NotifyIconW(NIM_ADD, &nid);
#endif
}

void BackgroundController::trayRemove() {
#ifdef Q_OS_WIN
    if (!m_hwnd || !m_trayShown)
        return;
    NOTIFYICONDATAW nid{};
    nid.cbSize = sizeof(nid);
    nid.hWnd = static_cast<HWND>(m_hwnd);
    nid.uID = kTrayId;
    Shell_NotifyIconW(NIM_DELETE, &nid);
    m_trayShown = false;
#endif
}

void BackgroundController::trayTip() {
#ifdef Q_OS_WIN
    if (!m_hwnd || !m_trayShown)
        return;
    NOTIFYICONDATAW nid{};
    nid.cbSize = sizeof(nid);
    nid.hWnd = static_cast<HWND>(m_hwnd);
    nid.uID = kTrayId;
    nid.uFlags = NIF_TIP;
    copyTip(nid.szTip, ARRAYSIZE(nid.szTip), m_status.isEmpty() ? QStringLiteral("Serika Code") : m_status);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
#endif
}

#ifdef Q_OS_WIN
void BackgroundController::trayEvent(unsigned int message) {
    if (message == WM_LBUTTONUP || message == NIN_SELECT)
        show();
    else if (message == WM_RBUTTONUP || message == WM_CONTEXTMENU)
        menu();
}

void BackgroundController::trayRecreate() {
    const bool was = m_trayShown;
    m_trayShown = false;
    if (was || enabled())
        trayAdd();
}

void BackgroundController::menu() {
    HWND hwnd = static_cast<HWND>(m_hwnd);
    HMENU popup = CreatePopupMenu();
    AppendMenuW(popup, MF_STRING, kOpen, tr("Open Serika Code").toStdWString().c_str());
    AppendMenuW(popup, MF_STRING | (m_wake ? MF_CHECKED : MF_UNCHECKED), kWake, tr("Listen for “Hey Serika”").toStdWString().c_str());
    AppendMenuW(popup, MF_SEPARATOR, 0, nullptr);
    AppendMenuW(popup, MF_STRING, kQuit, tr("Quit Serika Code").toStdWString().c_str());
    SetMenuDefaultItem(popup, kOpen, FALSE);
    POINT at;
    GetCursorPos(&at);
    // The menu closes when you click elsewhere only if its window is in front.
    SetForegroundWindow(hwnd);
    const UINT chosen = TrackPopupMenu(popup, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, at.x, at.y, 0, hwnd, nullptr);
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(popup);
    if (chosen == kOpen)
        show();
    else if (chosen == kWake)
        emit wakeToggled(!m_wake);
    else if (chosen == kQuit)
        quit();
}
#endif
