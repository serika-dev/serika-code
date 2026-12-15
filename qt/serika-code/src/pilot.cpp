#include "pilot.h"
#include "ipcclient.h"

#include <QCursor>
#include <QDateTime>
#include <QDesktopServices>
#include <QGuiApplication>
#include <QImage>
#include <QLinearGradient>
#include <QPainter>
#include <QPainterPath>
#include <QQuickWindow>
#include <QRadialGradient>
#include <QScreen>
#include <QSettings>
#include <QUrl>
#include <QUuid>
#include <QWindow>

#ifdef Q_OS_WIN
#include <windows.h>
#endif

#ifdef Q_OS_MACOS
// pilot_mac.mm: sharing type none, all spaces, above full-screen apps.
bool pilotPrepareMacWindow(WId id, bool overlay);
#endif

namespace {
QString str(const QVariantMap &map, const char *key) { return map.value(QLatin1String(key)).toString(); }
} // namespace

PilotController::PilotController(IpcClient *ipc, QObject *parent) : QObject(parent), m_ipc(ipc) {
    m_speed = QSettings().value(QStringLiteral("pilot/speed"), 1.0).toDouble();
    m_noticeTimer.setSingleShot(true);
    connect(&m_noticeTimer, &QTimer::timeout, this, [this]() { setNotice(QString(), 0); });
    m_overlayTimer.setSingleShot(true);
    connect(&m_overlayTimer, &QTimer::timeout, this, &PilotController::clearOverlay);
    m_stoppedTimer.setSingleShot(true);
    connect(&m_stoppedTimer, &QTimer::timeout, this, [this]() {
        m_recentlyStopped = false;
        emit stateChanged();
    });
    connect(ipc, &IpcClient::pilotEvent, this, &PilotController::onEvent);
    // Pilot is on for the chat it was turned on in; opening another chat turns it off.
    connect(ipc, &IpcClient::pilotModeChanged, this, [this]() {
        m_pilotChat = m_ipc->property("activeSession").toString();
        if (m_ipc->pilotMode())
            refresh();
    });
    connect(ipc, &IpcClient::activeSessionChanged, this, &PilotController::syncChatScope);
    connect(qApp, &QGuiApplication::screenRemoved, this, &PilotController::screenChanged);
    connect(qApp, &QGuiApplication::screenAdded, this, &PilotController::screenChanged);

    m_shotPrefix = qEnvironmentVariable("SERIKA_PILOT_SHOTS");
    const QString scene = qEnvironmentVariable("SERIKA_PILOT_DEMO");
    if (!scene.isEmpty() || !m_shotPrefix.isEmpty())
        loadDemo(scene.isEmpty() ? QStringLiteral("teach") : scene);
}

void PilotController::syncChatScope() {
    if (!m_ipc->pilotMode())
        return;
    const QString now = m_ipc->property("activeSession").toString();
    if (m_pilotChat.isEmpty()) {
        // A new chat got its id when its first message started.
        m_pilotChat = now;
    } else if (now != m_pilotChat && !armed()) {
        m_ipc->setPilotMode(false);
    }
}

bool PilotController::overlaySupported() const {
    if (QGuiApplication::platformName() == QLatin1String("wayland"))
        return false;
    return m_state.value(QStringLiteral("overlay"), true).toBool();
}

bool PilotController::showing() const {
    if (!m_approvals.isEmpty() || m_recentlyStopped)
        return true;
    return armed() && (active() || paused());
}

void PilotController::onEvent(const QVariantMap &event) {
    const QString kind = str(event, "kind");
    if (kind == QLatin1String("state")) {
        applyState(event);
    } else if (kind == QLatin1String("status")) {
        m_status = str(event, "status");
        emit stateChanged();
    } else if (kind == QLatin1String("approval")) {
        QVariantMap approval = event;
        approval.insert(QStringLiteral("shownAt"), QDateTime::currentMSecsSinceEpoch());
        m_approvals.append(approval);
        emit approvalChanged();
        emit stateChanged();
    } else if (kind == QLatin1String("approvalDone")) {
        const QString id = str(event, "id");
        for (int i = 0; i < m_approvals.size(); ++i) {
            if (m_approvals.at(i).toMap().value(QStringLiteral("id")).toString() == id) {
                m_approvals.removeAt(i);
                emit approvalChanged();
                emit stateChanged();
                break;
            }
        }
    } else if (kind == QLatin1String("target")) {
        m_target = event;
        m_target.insert(QStringLiteral("serial"), ++m_targetSerial);
        emit targetChanged();
    } else if (kind == QLatin1String("overlay")) {
        setDisplay(event.value(QStringLiteral("display")).toMap());
        m_items = event.value(QStringLiteral("items")).toList();
        m_caption = str(event, "caption");
        const int ms = event.value(QStringLiteral("durationMs")).toInt();
        if (ms > 0)
            m_overlayTimer.start(ms);
        else
            m_overlayTimer.stop();
        emit overlayChanged();
    } else if (kind == QLatin1String("overlayClear")) {
        clearOverlay();
    } else if (kind == QLatin1String("display")) {
        setDisplay(event.value(QStringLiteral("display")).toMap());
    } else if (kind == QLatin1String("hide") || kind == QLatin1String("show")) {
        const bool hidden = kind == QLatin1String("hide");
        if (hidden != m_captureHidden) {
            m_captureHidden = hidden;
            emit captureHiddenChanged();
        }
    } else if (kind == QLatin1String("paused")) {
        setNotice(tr("Paused because you moved the mouse or typed. Press Resume to hand control back."), 0);
    } else if (kind == QLatin1String("escOnce")) {
        setNotice(tr("Press Esc again to stop Pilot"), 1200);
    } else if (kind == QLatin1String("stopped")) {
        setNotice(tr("Pilot stopped: %1").arg(str(event, "reason")), 4000);
        m_recentlyStopped = true;
        m_stoppedTimer.start(4000);
        m_approvals.clear();
        emit approvalChanged();
        emit stateChanged();
    } else if (kind == QLatin1String("reply")) {
        const QVariantMap result = event.value(QStringLiteral("result")).toMap();
        const QVariantMap platform = result.value(QStringLiteral("platform")).toMap();
        if (!platform.isEmpty()) {
            m_issues = platform.value(QStringLiteral("issues")).toList();
            emit stateChanged();
        }
    }
}

void PilotController::applyState(const QVariantMap &state) {
    const bool wasArmed = armed();
    const bool wasPaused = paused();
    m_state = state;
    const QString status = str(state, "status");
    if (!status.isEmpty())
        m_status = status;
    if (state.contains(QStringLiteral("issues")))
        m_issues = state.value(QStringLiteral("issues")).toList();
    if (!wasArmed && armed()) {
        // A fresh run: Pilot starts on the screen under the pointer until it picks one.
        m_display.clear();
        m_fallbackScreen = QGuiApplication::screenAt(QCursor::pos());
        m_status = tr("Getting ready");
        m_ipc->pilotCall(QStringLiteral("pilot.speed"), {{QStringLiteral("value"), m_speed}});
        if (m_prepared > 0)
            m_ipc->pilotCall(QStringLiteral("pilot.excluded"), {{QStringLiteral("value"), m_excluded}});
        emit screenChanged();
    }
    if (wasArmed && !armed()) {
        m_approvals.clear();
        m_target.clear();
        clearOverlay();
        emit approvalChanged();
        emit targetChanged();
    }
    if (wasPaused && !paused() && m_notice.startsWith(tr("Paused because")))
        setNotice(QString(), 0);
    emit stateChanged();
}

void PilotController::setNotice(const QString &text, int ms) {
    m_notice = text;
    if (ms > 0)
        m_noticeTimer.start(ms);
    else
        m_noticeTimer.stop();
    emit noticeChanged();
}

void PilotController::setDisplay(const QVariantMap &display) {
    if (display.isEmpty() || display == m_display)
        return;
    m_display = display;
    emit screenChanged();
}

void PilotController::clearOverlay() {
    m_overlayTimer.stop();
    if (m_items.isEmpty() && m_caption.isEmpty())
        return;
    m_items.clear();
    m_caption.clear();
    emit overlayChanged();
}

QScreen *PilotController::matchScreen() const {
    const QList<QScreen *> screens = QGuiApplication::screens();
    if (!m_display.isEmpty()) {
        const QString name = str(m_display, "name");
        const QRect rect(m_display.value(QStringLiteral("x")).toInt(), m_display.value(QStringLiteral("y")).toInt(),
                         m_display.value(QStringLiteral("width")).toInt(), m_display.value(QStringLiteral("height")).toInt());
        // Windows and X11 name displays the same way the backend does (\\.\DISPLAY1, eDP-1).
        for (QScreen *screen : screens)
            if (!name.isEmpty() && screen->name() == name)
                return screen;
        // macOS: the backend's rectangle is in points, which is Qt's logical geometry.
        for (QScreen *screen : screens)
            if (screen->geometry() == rect)
                return screen;
        // Otherwise the physical size and position.
        for (QScreen *screen : screens) {
            const QSizeF physical = QSizeF(screen->geometry().size()) * screen->devicePixelRatio();
            if (qAbs(physical.width() - rect.width()) <= 2 && qAbs(physical.height() - rect.height()) <= 2)
                return screen;
        }
    }
    if (m_fallbackScreen)
        return m_fallbackScreen;
    if (QScreen *under = QGuiApplication::screenAt(QCursor::pos()))
        return under;
    return QGuiApplication::primaryScreen();
}

QRect PilotController::screenRect() const {
    QScreen *screen = matchScreen();
    QRect rect = screen ? screen->geometry() : QRect(0, 0, 1280, 800);
    // The screenshot harness draws a smaller overlay that is easy to look at.
    if (!m_shotPrefix.isEmpty())
        rect = QRect(rect.topLeft(), QSize(1280, 800));
    return rect;
}

QString PilotController::screenName() const {
    QScreen *screen = matchScreen();
    return screen ? screen->name() : QString();
}

void PilotController::stop() {
    if (demo()) {
        m_state.insert(QStringLiteral("armed"), false);
        m_state.insert(QStringLiteral("active"), false);
        emit stateChanged();
        return;
    }
    m_ipc->pilotCall(QStringLiteral("pilot.stop"), {{QStringLiteral("reason"), tr("you pressed Stop")}});
}

void PilotController::resume() {
    setNotice(QString(), 0);
    m_ipc->pilotCall(QStringLiteral("pilot.resume"));
}

void PilotController::setSpeed(double value) {
    value = qBound(0.25, value, 3.0);
    if (qFuzzyCompare(value, m_speed))
        return;
    m_speed = value;
    QSettings().setValue(QStringLiteral("pilot/speed"), value);
    m_ipc->pilotCall(QStringLiteral("pilot.speed"), {{QStringLiteral("value"), value}});
    emit stateChanged();
}

void PilotController::sendNote(const QString &text) {
    const QString trimmed = text.trimmed();
    if (trimmed.isEmpty())
        return;
    m_ipc->pilotCall(QStringLiteral("pilot.note"), {{QStringLiteral("text"), trimmed}});
    setNotice(tr("Pilot will read that at its next step"), 2500);
}

void PilotController::answer(bool allow) {
    if (m_approvals.isEmpty())
        return;
    const QString id = m_approvals.first().toMap().value(QStringLiteral("id")).toString();
    m_approvals.removeFirst();
    emit approvalChanged();
    emit stateChanged();
    if (!demo())
        m_ipc->pilotCall(QStringLiteral("approval.resolve"), {{QStringLiteral("id"), id}, {QStringLiteral("allow"), allow}});
}

bool PilotController::prepareWindow(QObject *object, bool overlay) {
    auto *window = qobject_cast<QWindow *>(object);
    if (!window)
        return false;
    bool excluded = false;
#ifdef Q_OS_WIN
    HWND hwnd = reinterpret_cast<HWND>(window->winId());
    const LONG_PTR ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    // No taskbar button, and clicks on the pill do not pull focus from the app Pilot drives.
    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW);
    // WDA_EXCLUDEFROMCAPTURE (Windows 10 2004+): the window is not in any screen capture, so the
    // model never sees Pilot's own glow, rings or pill.
    excluded = SetWindowDisplayAffinity(hwnd, 0x00000011) != 0;
    Q_UNUSED(overlay);
#elif defined(Q_OS_MACOS)
    excluded = pilotPrepareMacWindow(window->winId(), overlay);
#else
    Q_UNUSED(overlay);
#endif
    ++m_prepared;
    m_excluded = m_excluded && excluded;
    if (!demo())
        m_ipc->pilotCall(QStringLiteral("pilot.excluded"), {{QStringLiteral("value"), m_excluded}});
    return excluded;
}

void PilotController::setActivatable(QObject *object, bool on) {
    auto *window = qobject_cast<QWindow *>(object);
    if (!window)
        return;
#ifdef Q_OS_WIN
    HWND hwnd = reinterpret_cast<HWND>(window->winId());
    LONG_PTR ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    ex = on ? (ex & ~LONG_PTR(WS_EX_NOACTIVATE)) : (ex | WS_EX_NOACTIVATE);
    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
    if (on)
        SetForegroundWindow(hwnd);
#else
    window->setFlag(Qt::WindowDoesNotAcceptFocus, !on);
#ifdef Q_OS_MACOS
    pilotPrepareMacWindow(window->winId(), false);
#endif
    if (on)
        window->requestActivate();
#endif
}

void PilotController::refresh() {
    if (!demo())
        m_ipc->pilotCall(QStringLiteral("pilot.status"));
}

void PilotController::requestPermissions() {
    m_ipc->pilotCall(QStringLiteral("pilot.permissions"));
}

void PilotController::openUrl(const QString &url) {
    if (!url.isEmpty())
        QDesktopServices::openUrl(QUrl(url));
}

void PilotController::loadDemo(const QString &scene) {
    m_demoScene = scene;
    QVariantMap state{{QStringLiteral("armed"), true},
                      {QStringLiteral("active"), scene != QLatin1String("consent")},
                      {QStringLiteral("paused"), scene == QLatin1String("paused")},
                      {QStringLiteral("pausedReason"), scene == QLatin1String("paused") ? tr("You took over") : QString()},
                      {QStringLiteral("label"), tr("Rename the quarterly report and save it")},
                      {QStringLiteral("mode"), QStringLiteral("standard")},
                      {QStringLiteral("overlay"), true}};
    m_state = state;
    m_status = scene == QLatin1String("paused") ? QString()
               : scene == QLatin1String("teach") ? QStringLiteral("Showing you something")
               : QStringLiteral("Clicking “Save”…");
    if (scene == QLatin1String("click")) {
        m_target = {{QStringLiteral("x"), 0.625}, {QStringLiteral("y"), 0.34}, {QStringLiteral("action"), QStringLiteral("click")},
                    {QStringLiteral("label"), QStringLiteral("Save")}, {QStringLiteral("serial"), ++m_targetSerial}};
    }
    if (scene == QLatin1String("teach")) {
        m_items = {
            QVariantMap{{QStringLiteral("type"), QStringLiteral("circle")}, {QStringLiteral("x"), 0.625}, {QStringLiteral("y"), 0.34},
                        {QStringLiteral("r"), 0.028}, {QStringLiteral("label"), QStringLiteral("Save")}, {QStringLiteral("color"), QStringLiteral("accent")}},
            QVariantMap{{QStringLiteral("type"), QStringLiteral("arrow")}, {QStringLiteral("x1"), 0.42}, {QStringLiteral("y1"), 0.56},
                        {QStringLiteral("x2"), 0.6}, {QStringLiteral("y2"), 0.37}, {QStringLiteral("label"), QString()}, {QStringLiteral("color"), QStringLiteral("accent")}},
            QVariantMap{{QStringLiteral("type"), QStringLiteral("box")}, {QStringLiteral("x"), 0.24}, {QStringLiteral("y"), 0.25},
                        {QStringLiteral("w"), 0.28}, {QStringLiteral("h"), 0.06}, {QStringLiteral("label"), QStringLiteral("File name")}, {QStringLiteral("color"), QStringLiteral("yellow")}},
            QVariantMap{{QStringLiteral("type"), QStringLiteral("text")}, {QStringLiteral("x"), 0.26}, {QStringLiteral("y"), 0.6},
                        {QStringLiteral("text"), QStringLiteral("Step 2: save it")}, {QStringLiteral("color"), QStringLiteral("white")}},
        };
        m_caption = QStringLiteral("Type the new name, then click Save to keep it. I'll wait for you.");
    }
    if (scene == QLatin1String("confirm")) {
        m_approvals = {QVariantMap{{QStringLiteral("id"), QStringLiteral("demo")}, {QStringLiteral("title"), tr("Pilot wants to go ahead")},
                                   {QStringLiteral("detail"), QStringLiteral("Send the email “Q3 report” to ana@example.com with report-q3.pdf attached")},
                                   {QStringLiteral("destructive"), true}, {QStringLiteral("delayMs"), 3000}, {QStringLiteral("purpose"), QStringLiteral("confirm")},
                                   {QStringLiteral("shownAt"), QDateTime::currentMSecsSinceEpoch()}}};
    } else if (scene == QLatin1String("consent")) {
        m_approvals = {QVariantMap{{QStringLiteral("id"), QStringLiteral("demo")}, {QStringLiteral("title"), tr("Allow Serika to control your computer?")},
                                   {QStringLiteral("detail"), QStringLiteral("For “Rename the quarterly report and save it”, Serika Pilot will see your screen and use your mouse and keyboard while this chat runs. Move the mouse to take over; press Esc twice to stop.")},
                                   {QStringLiteral("destructive"), true}, {QStringLiteral("delayMs"), 0}, {QStringLiteral("purpose"), QStringLiteral("consent")},
                                   {QStringLiteral("shownAt"), QDateTime::currentMSecsSinceEpoch()}}};
    } else if (scene == QLatin1String("paused")) {
        m_notice = tr("Paused because you moved the mouse or typed. Press Resume to hand control back.");
    }
}

bool PilotController::saveShot(QObject *object, const QString &path, bool backdrop) {
    auto *window = qobject_cast<QQuickWindow *>(object);
    if (!window)
        return false;
    QImage shot = window->grabWindow();
    if (shot.isNull())
        return false;
    // Work in device pixels: the backdrop and the grab then line up at any display scaling.
    const qreal scale = shot.devicePixelRatio();
    shot.setDevicePixelRatio(1.0);
    if (!backdrop)
        return shot.save(path);
    // A made-up desktop (never the user's real screen): a wallpaper and a document window with
    // a Save button where the demo points.
    QImage canvas(shot.size(), QImage::Format_ARGB32_Premultiplied);
    const qreal w = canvas.width(), h = canvas.height();
    QPainter p(&canvas);
    p.setRenderHint(QPainter::Antialiasing);
    QLinearGradient wall(0, 0, w, h);
    wall.setColorAt(0, QColor(QStringLiteral("#1e1b4b")));
    wall.setColorAt(0.55, QColor(QStringLiteral("#312e81")));
    wall.setColorAt(1, QColor(QStringLiteral("#0f172a")));
    p.fillRect(canvas.rect(), wall);
    QRadialGradient glow(w * 0.8, h * 0.15, w * 0.5);
    glow.setColorAt(0, QColor(236, 72, 153, 70));
    glow.setColorAt(1, QColor(236, 72, 153, 0));
    p.fillRect(canvas.rect(), glow);
    // The document only behind the full overlay, not behind the small pill.
    if (h > 400 * scale) {
        const QRectF doc(w * 0.18, h * 0.14, w * 0.62, h * 0.66);
        p.setPen(Qt::NoPen);
        p.setBrush(QColor(0, 0, 0, 90));
        p.drawRoundedRect(doc.translated(0, 10), 14, 14);
        p.setBrush(QColor(QStringLiteral("#f8fafc")));
        p.drawRoundedRect(doc, 12, 12);
        p.setBrush(QColor(QStringLiteral("#e2e8f0")));
        QPainterPath bar;
        bar.addRoundedRect(QRectF(doc.left(), doc.top(), doc.width(), 44), 12, 12);
        p.drawPath(bar);
        p.setBrush(QColor(QStringLiteral("#cbd5e1")));
        for (int i = 0; i < 3; ++i)
            p.drawEllipse(QPointF(doc.left() + 22 + i * 20, doc.top() + 22), 6, 6);
        p.setPen(QColor(QStringLiteral("#334155")));
        QFont font = p.font();
        font.setPixelSize(int(h * 0.022));
        p.setFont(font);
        p.drawText(QRectF(doc.left() + 90, doc.top(), doc.width(), 44), Qt::AlignVCenter, QStringLiteral("Quarterly report — Draft"));
        // The file name field and the Save button the demo annotations point at.
        p.setPen(QPen(QColor(QStringLiteral("#94a3b8")), 1.5));
        p.setBrush(Qt::white);
        p.drawRoundedRect(QRectF(w * 0.245, h * 0.255, w * 0.27, h * 0.05), 6, 6);
        p.setPen(QColor(QStringLiteral("#475569")));
        p.drawText(QRectF(w * 0.255, h * 0.255, w * 0.26, h * 0.05), Qt::AlignVCenter, QStringLiteral("report-q3-final"));
        p.setPen(Qt::NoPen);
        p.setBrush(QColor(QStringLiteral("#2563eb")));
        p.drawRoundedRect(QRectF(w * 0.59, h * 0.315, w * 0.07, h * 0.05), 6, 6);
        p.setPen(Qt::white);
        p.drawText(QRectF(w * 0.59, h * 0.315, w * 0.07, h * 0.05), Qt::AlignCenter, QStringLiteral("Save"));
        p.setPen(Qt::NoPen);
        p.setBrush(QColor(QStringLiteral("#e2e8f0")));
        for (int i = 0; i < 9; ++i)
            p.drawRoundedRect(QRectF(doc.left() + 40, h * 0.42 + i * h * 0.035, doc.width() * (i % 3 == 2 ? 0.5 : 0.82), h * 0.012), 4, 4);
    }
    p.drawImage(0, 0, shot);
    p.end();
    return canvas.save(path);
}
