#include "voice.h"
#include "ipcclient.h"
#include "pilot.h"

#include <QCoreApplication>
#include <QDesktopServices>
#include <QGuiApplication>
#include <QJsonArray>
#include <QJsonDocument>
#include <QKeyEvent>
#include <QUrl>

#ifdef Q_OS_MACOS
#include <QPermissions>
#endif

namespace {
QString str(const QVariantMap &map, const char *key) { return map.value(QLatin1String(key)).toString(); }
} // namespace

VoiceController::VoiceController(IpcClient *ipc, PilotController *pilot, QObject *parent)
    : QObject(parent), m_ipc(ipc), m_pilot(pilot) {
    connect(ipc, &IpcClient::voiceEvent, this, &VoiceController::onEvent);
    connect(ipc, &IpcClient::uiChanged, this, [this]() {
        emit settingsChanged();
        emit statusChanged();
        reconfigure();
    });
    connect(ipc, &IpcClient::pilotModeChanged, this, [this]() {
        emit settingsChanged();
        reconfigure();
    });
    // Words said while Pilot was getting ready reach it as soon as it holds the computer.
    connect(pilot, &PilotController::stateChanged, this, [this]() {
        flushNotes();
        emit settingsChanged();
        reconfigure();
    });
    connect(ipc, &IpcClient::runningChanged, this, [this]() {
        if (!m_ipc->running() && !m_pilot->armed())
            m_pendingNotes.clear();
    });
    m_hudTimer.setSingleShot(true);
    m_hudTimer.setInterval(1600);
    connect(&m_hudTimer, &QTimer::timeout, this, [this]() {
        m_hud = false;
        emit instantChanged();
    });
    // The last phrase stays on screen for a moment after it was sent.
    m_partialTimer.setSingleShot(true);
    m_partialTimer.setInterval(2500);
    connect(&m_partialTimer, &QTimer::timeout, this, [this]() {
        if (m_speaking)
            return;
        m_partial.clear();
        emit partialChanged();
    });
    qApp->installEventFilter(this);

    m_demo = qEnvironmentVariable("SERIKA_VOICE_DEMO");
    if (!m_demo.isEmpty())
        loadDemo(m_demo);
    else
        QTimer::singleShot(1200, this, &VoiceController::refresh);
}

QVariant VoiceController::ui(const char *key, const QVariant &fallback) const {
    const QVariant value = m_ipc->ui().value(QLatin1String(key));
    return value.isValid() && !value.isNull() ? value : fallback;
}

QString VoiceController::model() const {
    // Not chosen yet: the backend's pick (the accurate English model once it is downloaded, the
    // small one for people who have only that, and the accurate one to offer on a new setup).
    const QString fallback = m_status.value(QStringLiteral("defaultModel"), QStringLiteral("en")).toString();
    const QString chosen = ui("voiceModel", QString()).toString();
    return chosen.isEmpty() ? fallback : chosen;
}

bool VoiceController::ready() const {
    const QString current = model();
    for (const QVariant &m : m_status.value(QStringLiteral("models")).toList()) {
        const QVariantMap map = m.toMap();
        if (str(map, "id") == current)
            return map.value(QStringLiteral("installed")).toBool();
    }
    return false;
}

bool VoiceController::gameMode() const { return ui("voiceGame", false).toBool(); }

bool VoiceController::instantActive() const {
    // Game mode is your own choice; otherwise only while Pilot holds the computer, and never
    // when its chat is read-only (Pilot may look and point there, not press keys).
    if (gameMode())
        return true;
    return ui("voiceInstant", true).toBool() && m_ipc->pilotMode() && m_pilot->armed() && m_pilot->mode() != QLatin1String("read_only");
}

QString VoiceController::pttKey() const {
#ifdef Q_OS_MACOS
    return ui("voicePtt", QStringLiteral("alt+space")).toString();
#else
    return ui("voicePtt", QStringLiteral("ctrl+space")).toString();
#endif
}

QString VoiceController::pttLabel() const {
    const QString key = pttKey();
#ifdef Q_OS_MACOS
    if (key == QLatin1String("ctrl+space")) return QStringLiteral("⌘ Space");
    if (key == QLatin1String("alt+space")) return QStringLiteral("⌥ Space");
#else
    if (key == QLatin1String("ctrl+space")) return QStringLiteral("Ctrl+Space");
    if (key == QLatin1String("alt+space")) return QStringLiteral("Alt+Space");
#endif
    if (key == QLatin1String("f8")) return QStringLiteral("F8");
    if (key == QLatin1String("f9")) return QStringLiteral("F9");
    return QString();
}

bool VoiceController::matchesPtt(int key, Qt::KeyboardModifiers mods) const {
    const QString ptt = pttKey();
    const Qt::KeyboardModifiers relevant = mods & (Qt::ControlModifier | Qt::AltModifier | Qt::ShiftModifier | Qt::MetaModifier);
    if (ptt == QLatin1String("ctrl+space"))
        return key == Qt::Key_Space && relevant == Qt::ControlModifier;
    if (ptt == QLatin1String("alt+space"))
        return key == Qt::Key_Space && relevant == Qt::AltModifier;
    if (ptt == QLatin1String("f8"))
        return key == Qt::Key_F8 && relevant == Qt::NoModifier;
    if (ptt == QLatin1String("f9"))
        return key == Qt::Key_F9 && relevant == Qt::NoModifier;
    return false;
}

bool VoiceController::eventFilter(QObject *watched, QEvent *event) {
    const QEvent::Type type = event->type();
    if (type != QEvent::KeyPress && type != QEvent::KeyRelease && type != QEvent::ShortcutOverride)
        return QObject::eventFilter(watched, event);
    // Only the window gets to decide; the same key is offered to its items afterwards.
    if (!watched->isWindowType())
        return QObject::eventFilter(watched, event);
    auto *key = static_cast<QKeyEvent *>(event);
    if (type == QEvent::ShortcutOverride) {
        if (matchesPtt(key->key(), key->modifiers())) {
            event->accept();
            return true;
        }
        return false;
    }
    if (type == QEvent::KeyPress && matchesPtt(key->key(), key->modifiers())) {
        if (!key->isAutoRepeat() && !m_pttDown) {
            m_pttDown = true;
            m_pttTimer.start();
            m_pttWasListening = m_listening || m_starting;
            if (!m_pttWasListening)
                start();
        }
        return true;
    }
    if (type == QEvent::KeyRelease && m_pttDown && !key->isAutoRepeat()) {
        const int k = key->key();
        const bool comboKey = k == Qt::Key_Space || k == Qt::Key_F8 || k == Qt::Key_F9 || k == Qt::Key_Control || k == Qt::Key_Alt || k == Qt::Key_Meta;
        if (!comboKey)
            return false;
        m_pttDown = false;
        const qint64 held = m_pttTimer.elapsed();
        if (m_pttWasListening)
            stop(true); // pressing it while listening stops
        else if (held >= 350)
            stop(true); // push to talk: let go and it is sent
        // A quick tap keeps listening, hands-free, until the next tap or a click.
        return true;
    }
    return false;
}

QVariantMap VoiceController::options() const {
    QVariantMap o{{QStringLiteral("model"), model()},
                  {QStringLiteral("language"), ui("voiceLanguage", QString()).toString()},
                  {QStringLiteral("device"), ui("voiceDevice", QString()).toString()},
                  {QStringLiteral("endSilenceMs"), ui("voiceEndSilence", 700).toInt()},
                  {QStringLiteral("instant"), instantActive()},
                  {QStringLiteral("game"), gameMode()}};
    const QJsonDocument bindings = QJsonDocument::fromJson(ui("voiceBindings", QString()).toString().toUtf8());
    if (bindings.isArray() && !bindings.array().isEmpty())
        o.insert(QStringLiteral("bindings"), bindings.array().toVariantList());
    return o;
}

void VoiceController::reconfigure() {
    if (!m_listening || !m_demo.isEmpty())
        return;
    const QVariantMap now = options();
    if (now == m_lastOptions)
        return;
    m_lastOptions = now;
    m_ipc->voiceCall(QStringLiteral("voice.configure"), now);
}

void VoiceController::toggle() {
    if (m_listening || m_starting)
        stop(true);
    else
        start();
}

void VoiceController::start() {
    if (!m_demo.isEmpty()) {
        m_listening = true;
        emit stateChanged();
        return;
    }
    if (m_listening || m_starting)
        return;
    if (!ready()) {
        requestDownload(model());
        return;
    }
#ifdef Q_OS_MACOS
    // macOS asks once; the backend that opens the microphone runs as part of this app.
    QMicrophonePermission permission;
    switch (qApp->checkPermission(permission)) {
    case Qt::PermissionStatus::Undetermined:
        qApp->requestPermission(permission, this, [this](const QPermission &p) {
            if (p.status() == Qt::PermissionStatus::Granted)
                startAfterPermission();
            else
                setError(tr("macOS is blocking the microphone. Turn on Serika Code in System Settings › Privacy & Security › Microphone."),
                         QStringLiteral("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"));
        });
        return;
    case Qt::PermissionStatus::Denied:
        setError(tr("macOS is blocking the microphone. Turn on Serika Code in System Settings › Privacy & Security › Microphone."),
                 QStringLiteral("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"));
        return;
    case Qt::PermissionStatus::Granted:
        break;
    }
#endif
    startAfterPermission();
}

void VoiceController::startAfterPermission() {
    setError(QString());
    m_starting = true;
    m_loading = true;
    m_partial.clear();
    m_lastOptions = options();
    emit partialChanged();
    emit stateChanged();
    m_ipc->voiceCall(QStringLiteral("voice.start"), m_lastOptions);
}

void VoiceController::stop(bool flush) {
    if (!m_demo.isEmpty()) {
        m_listening = false;
        emit stateChanged();
        return;
    }
    if (!m_listening && !m_starting)
        return;
    m_starting = false;
    m_listening = false;
    m_loading = false;
    m_speaking = false;
    m_level = 0;
    emit stateChanged();
    emit levelChanged();
    m_ipc->voiceCall(QStringLiteral("voice.stop"), {{QStringLiteral("flush"), flush}});
}

void VoiceController::refresh() {
    if (m_demo.isEmpty())
        m_ipc->voiceCall(QStringLiteral("voice.status"));
}

void VoiceController::requestDownload(const QString &model) {
    m_askDownload = model.isEmpty() ? this->model() : model;
    emit askDownloadChanged();
    refresh();
}

void VoiceController::confirmDownload(bool yes, const QString &instead) {
    const QString model = instead.isEmpty() ? m_askDownload : instead;
    m_askDownload.clear();
    emit askDownloadChanged();
    if (!yes || model.isEmpty())
        return;
    if (this->model() != model)
        m_ipc->setUi(QStringLiteral("voiceModel"), model);
    m_installing = model;
    m_done = 0;
    m_total = 0;
    for (const QVariant &m : m_status.value(QStringLiteral("models")).toList())
        if (str(m.toMap(), "id") == model)
            m_total = m.toMap().value(QStringLiteral("downloadSize")).toDouble();
    m_downloadError.clear();
    emit downloadChanged();
    m_ipc->voiceCall(QStringLiteral("voice.install"), {{QStringLiteral("model"), model}});
}

void VoiceController::cancelInstall() {
    m_ipc->voiceCall(QStringLiteral("voice.cancelInstall"));
}

void VoiceController::remove(const QString &what) {
    if (m_listening)
        stop(false);
    m_ipc->voiceCall(QStringLiteral("voice.remove"), {{QStringLiteral("what"), what}});
}

void VoiceController::listDevices() {
    if (m_demo.isEmpty())
        m_ipc->voiceCall(QStringLiteral("voice.devices"));
}

void VoiceController::testMic() {
    if (m_testingMic || !m_demo.isEmpty())
        return;
    m_testingMic = true;
    m_micTest.clear();
    emit micTestChanged();
    m_ipc->voiceCall(QStringLiteral("voice.micTest"), {{QStringLiteral("device"), ui("voiceDevice", QString()).toString()}});
}

void VoiceController::warm() {
    if (!m_demo.isEmpty() || !ready())
        return;
    const QString current = model();
    const QString language = ui("voiceLanguage", QString()).toString();
    const QString key = current + QLatin1Char(':') + language;
    if (key == m_warmed)
        return;
    m_warmed = key;
    m_ipc->voiceCall(QStringLiteral("voice.warm"), {{QStringLiteral("model"), current}, {QStringLiteral("language"), language}});
}

void VoiceController::dismissError() { setError(QString()); }

void VoiceController::openUrl(const QString &url) {
    if (!url.isEmpty())
        QDesktopServices::openUrl(QUrl(url));
}

QString VoiceController::formatSize(double bytes) const {
    if (bytes >= 1e9)
        return QStringLiteral("%1 GB").arg(bytes / 1e9, 0, 'f', 1);
    if (bytes >= 1e6)
        return QStringLiteral("%1 MB").arg(qRound(bytes / 1e6));
    return QStringLiteral("%1 KB").arg(qMax(1, qRound(bytes / 1e3)));
}

void VoiceController::setError(const QString &text, const QString &url) {
    if (m_error == text && m_errorUrl == url)
        return;
    m_error = text;
    m_errorUrl = url;
    emit errorChanged();
}

void VoiceController::flushNotes() {
    if (m_pendingNotes.isEmpty() || !m_pilot->armed())
        return;
    const QStringList notes = m_pendingNotes;
    m_pendingNotes.clear();
    for (const QString &note : notes)
        m_pilot->sendNote(note);
}

void VoiceController::onEvent(const QVariantMap &event) {
    const QString kind = str(event, "kind");
    if (kind == QLatin1String("reply")) {
        onReply(str(event, "method"), event.value(QStringLiteral("ok")).toBool(), str(event, "error"), event.value(QStringLiteral("result")));
    } else if (kind == QLatin1String("state")) {
        const bool listening = event.value(QStringLiteral("listening")).toBool();
        m_loading = listening && event.value(QStringLiteral("loading")).toBool();
        if (!listening) {
            m_listening = false;
            m_starting = false;
            m_speaking = false;
            m_level = 0;
            emit levelChanged();
        } else if (m_starting || m_listening) {
            m_listening = true;
            m_starting = false;
        }
        emit stateChanged();
    } else if (kind == QLatin1String("level")) {
        m_level = event.value(QStringLiteral("level")).toDouble();
        m_speaking = event.value(QStringLiteral("speaking")).toBool();
        emit levelChanged();
    } else if (kind == QLatin1String("partial")) {
        m_partialTimer.stop();
        m_partial = str(event, "text");
        emit partialChanged();
    } else if (kind == QLatin1String("final")) {
        onFinal(event);
    } else if (kind == QLatin1String("instant")) {
        const QString error = str(event, "error");
        m_instantLabel = error.isEmpty() ? str(event, "label") : str(event, "label") + QStringLiteral(" — ") + error;
        ++m_instantSerial;
        m_hud = true;
        m_hudTimer.start();
        emit instantChanged();
    } else if (kind == QLatin1String("download")) {
        if (event.value(QStringLiteral("finished")).toBool()) {
            m_installing.clear();
            emit downloadChanged();
            refresh();
        } else if (event.contains(QStringLiteral("error"))) {
            m_installing.clear();
            const QString error = str(event, "error");
            m_downloadError = error.contains(QLatin1String("cancelled")) ? QString() : error;
            emit downloadChanged();
            refresh();
        } else {
            m_installing = str(event, "model");
            m_done = event.value(QStringLiteral("done")).toDouble();
            m_total = event.value(QStringLiteral("total")).toDouble();
            emit downloadChanged();
        }
    } else if (kind == QLatin1String("error")) {
        setError(str(event, "message"));
    } else if (kind == QLatin1String("warning")) {
        setError(str(event, "message"), str(event, "url"));
    }
}

void VoiceController::onReply(const QString &method, bool ok, const QString &error, const QVariant &result) {
    if (method == QLatin1String("voice.status") || method == QLatin1String("voice.remove") || method == QLatin1String("voice.install")) {
        if (method != QLatin1String("voice.status"))
            m_warmed.clear();
        if (ok) {
            m_status = result.toMap();
            m_installing = str(m_status, "installing");
            emit statusChanged();
            emit downloadChanged();
        } else if (method == QLatin1String("voice.remove")) {
            setError(error);
        }
    } else if (method == QLatin1String("voice.start")) {
        if (!ok) {
            m_starting = false;
            m_listening = false;
            m_loading = false;
            emit stateChanged();
            const bool blocked = error.contains(QLatin1String("blocking")) || error.contains(QLatin1String("refused"));
            setError(error, blocked ? str(m_status, "privacyUrl") : QString());
        }
    } else if (method == QLatin1String("voice.devices")) {
        if (ok) {
            m_devices = result.toList();
            emit devicesChanged();
        }
    } else if (method == QLatin1String("voice.micTest")) {
        m_testingMic = false;
        m_micTest = ok ? result.toMap() : QVariantMap{{QStringLiteral("error"), error}};
        emit micTestChanged();
    }
}

void VoiceController::onFinal(const QVariantMap &event) {
    const QString text = str(event, "text");
    const QString rest = str(event, "rest").trimmed();
    const QString command = str(event, "command");
    m_partial = text;
    emit partialChanged();
    m_partialTimer.start();
    if (event.value(QStringLiteral("game")).toBool())
        return; // game mode: commands only, nothing goes to the model
    if (command == QLatin1String("stop")) {
        if (m_pilot->armed())
            m_pilot->stop();
        else if (m_ipc->running())
            m_ipc->cancel();
        return;
    }
    if (command == QLatin1String("send")) {
        emit submitComposer();
        return;
    }
    if (rest.isEmpty())
        return;
    if (m_ipc->pilotMode()) {
        if (m_pilot->armed())
            m_pilot->sendNote(rest); // a redirect, read at Pilot's next step
        else if (m_ipc->running())
            m_pendingNotes << rest; // Pilot is starting; it gets this once it holds the computer
        else
            m_ipc->send(rest); // Pilot starts on the first phrase while you keep talking
        return;
    }
    emit appendToComposer(rest);
    if (ui("voiceAutoSend", false).toBool())
        emit submitComposer();
}

void VoiceController::loadDemo(const QString &scene) {
    // Screenshot harness: a made-up state for each picture.
    m_status = {{QStringLiteral("supported"), true},
                {QStringLiteral("defaultModel"), QStringLiteral("en-accurate")},
                {QStringLiteral("models"), QVariantList{
                     QVariantMap{{QStringLiteral("id"), QStringLiteral("en-accurate")}, {QStringLiteral("label"), QStringLiteral("English · accurate")},
                                 {QStringLiteral("description"), QStringLiteral("NVIDIA Parakeet: far fewer mistakes with accents, casual speech and noise. Text still appears while you speak and instant commands react at once; each phrase is re-read when you pause.")},
                                 {QStringLiteral("streaming"), true}, {QStringLiteral("recommended"), true}, {QStringLiteral("live"), QStringLiteral("en")},
                                 {QStringLiteral("size"), 661288526.0}, {QStringLiteral("installed"), scene != QLatin1String("download")},
                                 {QStringLiteral("downloadSize"), scene == QLatin1String("download") ? 742421294.0 : 0.0}},
                     QVariantMap{{QStringLiteral("id"), QStringLiteral("en")}, {QStringLiteral("label"), QStringLiteral("English · fast")},
                                 {QStringLiteral("description"), QStringLiteral("Small and quick to download. Text appears while you speak and instant commands react at once, but it often mishears accents, casual speech and noisy rooms.")},
                                 {QStringLiteral("streaming"), true}, {QStringLiteral("size"), 72654782.0}, {QStringLiteral("installed"), scene != QLatin1String("download")},
                                 {QStringLiteral("downloadSize"), scene == QLatin1String("download") ? 81132768.0 : 0.0}},
                     QVariantMap{{QStringLiteral("id"), QStringLiteral("multi")}, {QStringLiteral("label"), QStringLiteral("Multilingual")},
                                 {QStringLiteral("description"), QStringLiteral("Whisper base, 99 languages. Text arrives after each pause, not while you speak.")},
                                 {QStringLiteral("streaming"), false}, {QStringLiteral("languages"), true}, {QStringLiteral("size"), 160609290.0}, {QStringLiteral("installed"), false},
                                 {QStringLiteral("downloadSize"), 160609290.0}}}},
                {QStringLiteral("languages"), QVariantList{QVariantMap{{QStringLiteral("code"), QString()}, {QStringLiteral("name"), QStringLiteral("Detect automatically")}},
                                                           QVariantMap{{QStringLiteral("code"), QStringLiteral("en")}, {QStringLiteral("name"), QStringLiteral("English")}},
                                                           QVariantMap{{QStringLiteral("code"), QStringLiteral("de")}, {QStringLiteral("name"), QStringLiteral("Deutsch")}}}},
                {QStringLiteral("engine"), QVariantMap{{QStringLiteral("installed"), true}, {QStringLiteral("version"), QStringLiteral("2.0.4")}, {QStringLiteral("size"), 8477986.0}}},
                {QStringLiteral("dir"), QStringLiteral("C:/Users/you/AppData/Local/serika-code/voice")}};
    QVariantList bindings;
    const QList<QStringList> defaults{{"right", "tap", "right"}, {"left", "tap", "left"}, {"jump", "tap", "space"}, {"hold", "holdnext", ""},
                                      {"stop", "release", ""}, {"right click", "click", ""}};
    for (const QStringList &b : defaults)
        bindings << QVariantMap{{QStringLiteral("say"), b[0]}, {QStringLiteral("do"), b[1]}, {QStringLiteral("key"), b[2]}};
    m_status.insert(QStringLiteral("defaultBindings"), bindings);
    m_devices = {QVariantMap{{QStringLiteral("name"), QStringLiteral("Microphone (USB Audio)")}, {QStringLiteral("default"), true}}};
    if (scene == QLatin1String("listening") || scene == QLatin1String("pill")) {
        m_listening = true;
        m_speaking = true;
        m_level = 0.62;
        m_partial = scene == QLatin1String("pill") ? QStringLiteral("Then open the downloads folder") : QStringLiteral("Open the settings and turn on dark mode");
    }
    if (scene == QLatin1String("pill")) {
        m_instantLabel = QStringLiteral("→ Right");
        m_instantSerial = 1;
        m_hud = true;
    }
    if (scene == QLatin1String("download"))
        m_askDownload = QStringLiteral("en-accurate");
}
