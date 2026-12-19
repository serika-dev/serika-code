#include "ipcclient.h"

#include <QBuffer>
#include <QClipboard>
#include <QCoreApplication>
#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QFont>
#include <QGuiApplication>
#include <QImage>
#include <QJsonArray>
#include <cstring>
#include <QJsonDocument>
#include <QDesktopServices>
#include <QMimeData>
#include <QPainter>
#include <QScreen>
#include <QScopeGuard>
#include <QStandardPaths>
#include <QTextStream>
#include <QUuid>

namespace {
QString s(const char *text) { return QString::fromUtf8(text); }

QString toolDetail(const QString &arguments) {
    const QJsonObject obj = QJsonDocument::fromJson(arguments.toUtf8()).object();
    for (const char *key : {"path", "file_path", "command", "query", "pattern", "url", "from", "text", "key"}) {
        const QString value = obj.value(QString::fromLatin1(key)).toString();
        if (!value.isEmpty())
            return value.length() > 140 ? value.left(139) + QStringLiteral("…") : value;
    }
    if (obj.value(QStringLiteral("id")).isString())
        return obj.value(QStringLiteral("id")).toString();   // a background command, e.g. bg1
    if (obj.contains(QStringLiteral("id")))
        return QStringLiteral("element %1").arg(obj.value(QStringLiteral("id")).toInt());
    return {};
}

bool isEditTool(const QString &name) {
    static const QStringList names = {QStringLiteral("write_file"), QStringLiteral("replace_in_file"), QStringLiteral("apply_patch"),
                                      QStringLiteral("delete_file"), QStringLiteral("move_file"), QStringLiteral("Edit"),
                                      QStringLiteral("Write"), QStringLiteral("MultiEdit"), QStringLiteral("NotebookEdit")};
    return names.contains(name);
}

QString toStringValue(const QVariant &value) {
    if (value.typeId() == QMetaType::Bool)
        return value.toBool() ? QStringLiteral("true") : QStringLiteral("false");
    return value.toString();
}
} // namespace

IpcClient::IpcClient(bool demo, QObject *parent) : QObject(parent), m_demo(demo) {
    connect(&m_process, &QProcess::readyReadStandardOutput, this, &IpcClient::onReadyRead);
    connect(&m_process, &QProcess::errorOccurred, this, [this](QProcess::ProcessError) {
        if (m_restarting)
            return;
        m_bridgeError = m_process.errorString();
        emit bridgeErrorChanged();
    });
    connect(&m_process, &QProcess::finished, this, [this](int, QProcess::ExitStatus) {
        if (m_bridgeError.isEmpty() && !m_demo && !m_restarting) {
            m_bridgeError = QStringLiteral("The Serika agent stopped unexpectedly.");
            emit bridgeErrorChanged();
        }
    });
    m_queueTimer.setSingleShot(true);
    connect(&m_queueTimer, &QTimer::timeout, this, &IpcClient::resumeQueue);
    m_undoTimer.setSingleShot(true);
    m_undoTimer.setInterval(7000);
    connect(&m_undoTimer, &QTimer::timeout, this, &IpcClient::commitUndo);
    // A delete still waiting for its Undo window happens before the app closes.
    connect(qGuiApp, &QGuiApplication::aboutToQuit, this, [this] {
        commitUndo();
        m_process.waitForBytesWritten(1000);
    });
    // Browser: one decode thread for live frames, and ~60 Hz slots for moves and wheel turns.
    m_decodePool.setMaxThreadCount(1);
    m_moveTimer.setSingleShot(true);
    m_moveTimer.setInterval(16);
    connect(&m_moveTimer, &QTimer::timeout, this, [this]() {
        if (!m_pendingMove.isEmpty()) {
            flushMove();
            m_moveTimer.start();
        }
    });
    m_wheelTimer.setSingleShot(true);
    m_wheelTimer.setInterval(16);
    connect(&m_wheelTimer, &QTimer::timeout, this, [this]() {
        if (m_wheelDx != 0 || m_wheelDy != 0) {
            flushWheel();
            m_wheelTimer.start();
        }
    });
    // Model lists change on the server (staff edits, new models). Fetch again every few
    // minutes, and when the window comes back to the front after a while.
    m_modelsTimer.setInterval(5 * 60 * 1000);
    connect(&m_modelsTimer, &QTimer::timeout, this, [this] { refreshModels(60 * 1000); });
    m_modelsTimer.start();
    connect(qGuiApp, &QGuiApplication::applicationStateChanged, this, [this](Qt::ApplicationState state) {
        if (state == Qt::ApplicationActive)
            refreshModels(60 * 1000);
    });
    // Never hold the window on the splash for slow lists: after this, open with what is there.
    m_startupGrace.setSingleShot(true);
    m_startupGrace.setInterval(1500);
    connect(&m_startupGrace, &QTimer::timeout, this, [this]() {
        if (m_signedIn && !m_workspaceReady) {
            m_workspaceReady = true;
            updateStartup();
        }
    });
    startProcess();
}

IpcClient::~IpcClient() {
    // A frame being decoded reports back to this object; let it finish first.
    m_decodePool.waitForDone();
    if (m_process.state() != QProcess::NotRunning) {
        m_process.closeWriteChannel();
        if (!m_process.waitForFinished(1500)) {
            m_process.kill();
            m_process.waitForFinished(1000);
        }
    }
}

void IpcClient::startProcess() {
    m_startupStage = QStringLiteral("bridge");
    emit startupChanged();
    const QString program = findSerika();
    if (program.isEmpty()) {
        m_bridgeError = QStringLiteral("Could not find the serika command line. Build it with cargo first.");
        emit bridgeErrorChanged();
        return;
    }
    m_process.setProgram(program);
    m_process.setArguments({QStringLiteral("ipc")});
    m_process.setWorkingDirectory(QDir::currentPath());
    m_process.setProcessChannelMode(QProcess::SeparateChannels);
    m_process.start();
    if (!m_process.waitForStarted(5000)) {
        m_bridgeError = QStringLiteral("serika ipc did not start");
        emit bridgeErrorChanged();
        return;
    }
    if (!m_accountLoaded)
        m_startupWaiting.insert(QStringLiteral("account"));
    updateStartup();
    sendScaleHint();
    if (m_streamHolders > 0) {
        // A restarted agent: the panel still wants its live picture.
        m_browserStreaming = true;
        request(QStringLiteral("browser.stream"), {{QStringLiteral("on"), true}}, QStringLiteral("browserStream"));
    }
    request(QStringLiteral("settings.get"), {}, QStringLiteral("settings"));
    request(QStringLiteral("ui.get"), {}, QStringLiteral("ui"));
    request(QStringLiteral("remote.status"), {}, QStringLiteral("remote"));
    request(QStringLiteral("auth.background"), {}, QStringLiteral("background"));
    if (m_demo) {
        loadDemo();
        return;
    }
    refresh();
}

QString IpcClient::findSerika() const {
    const QString env = qEnvironmentVariable("SERIKA_BIN");
    if (!env.isEmpty() && QFileInfo::exists(env))
        return env;
#ifdef Q_OS_WIN
    const QString exe = QStringLiteral("serika.exe");
#else
    const QString exe = QStringLiteral("serika");
#endif
    const QString beside = QDir(QCoreApplication::applicationDirPath()).filePath(exe);
    if (QFileInfo::exists(beside))
        return beside;
    // Running from a source checkout: use whichever cargo build is newest.
    QDir dir(QCoreApplication::applicationDirPath());
    for (int i = 0; i < 7; ++i) {
        const QFileInfo debug(dir.filePath(QStringLiteral("target/debug/") + exe));
        const QFileInfo release(dir.filePath(QStringLiteral("target/release/") + exe));
        if (debug.exists() && release.exists())
            return debug.lastModified() > release.lastModified() ? debug.filePath() : release.filePath();
        if (release.exists())
            return release.filePath();
        if (debug.exists())
            return debug.filePath();
        if (!dir.cdUp())
            break;
    }
    const QString onPath = QStandardPaths::findExecutable(QStringLiteral("serika"));
#ifdef Q_OS_WIN
    return onPath;
#else
    if (!onPath.isEmpty())
        return onPath;
    // Started from a desktop menu or Finder, PATH may lack the folders install.sh and cargo use.
    // (The packages carry their own serika beside the app: Serika Code.app/Contents/MacOS,
    // the AppImage's and the .deb's bin folder, found above.)
    const QString home = QDir::homePath();
    return QStandardPaths::findExecutable(QStringLiteral("serika"),
                                          {home + QStringLiteral("/.local/bin"), home + QStringLiteral("/.cargo/bin"),
                                           QStringLiteral("/usr/local/bin"), QStringLiteral("/opt/homebrew/bin")});
#endif
}

void IpcClient::request(const QString &method, const QJsonObject &params, const QString &tag) {
    if (m_process.state() != QProcess::Running)
        return;
    const int id = m_nextId++;
    m_tags.insert(id, tag);
    QJsonObject payload{{QStringLiteral("id"), id}, {QStringLiteral("method"), method}};
    if (!params.isEmpty())
        payload.insert(QStringLiteral("params"), params);
    m_process.write(QJsonDocument(payload).toJson(QJsonDocument::Compact) + '\n');
}

void IpcClient::onReadyRead() {
    m_buffer += m_process.readAllStandardOutput();
    // Take every complete line out of the buffer at once: browser frames make lines of
    // hundreds of kilobytes, and shifting the rest of the buffer after each line adds up.
    const qsizetype last = m_buffer.lastIndexOf('\n');
    if (last < 0)
        return;
    const QByteArray chunk = m_buffer.left(last + 1);
    m_buffer.remove(0, last + 1);
    qsizetype start = 0;
    while (start < chunk.size()) {
        const qsizetype nl = chunk.indexOf('\n', start);
        if (nl < 0)
            break;
        const QByteArray line = chunk.mid(start, nl - start).trimmed();
        start = nl + 1;
        // Live browser frames are large; they are parsed and decoded off the UI thread.
        if (line.startsWith("{\"event\":\"browserImage\""))
            queueFrame(line);
        else if (!line.isEmpty())
            handleLine(line);
    }
}

void IpcClient::handleLine(const QByteArray &line) {
    const QJsonDocument doc = QJsonDocument::fromJson(line);
    if (!doc.isObject())
        return;
    const QJsonObject obj = doc.object();
    if (obj.contains(QStringLiteral("event"))) {
        handleEvent(obj);
        return;
    }
    const int id = obj.value(QStringLiteral("id")).toInt();
    QString tag = m_tags.take(id);
    // Once this answer is applied, the splash can move on.
    const auto loaded = qScopeGuard([this, tag]() { noteLoaded(tag); });
    if (tag.startsWith(QLatin1String("browserPoll#"))) {
        // A poll that left before the latest tab action describes the old state.
        if (tag.mid(12).toULongLong() != m_browserEpoch || m_browserInFlight)
            return;
        tag = QStringLiteral("browserPoll");
    } else if (tag == QLatin1String("browserAction")) {
        m_browserInFlight = false;
        QTimer::singleShot(0, this, &IpcClient::browserNext);
        tag = QStringLiteral("browser");
        // A newer action is waiting; its answer will describe the browser.
        if (!m_browserQueue.isEmpty() && obj.value(QStringLiteral("ok")).toBool())
            return;
    } else if ((tag == QLatin1String("connectors") || tag == QLatin1String("connectorImports")) && !obj.value(QStringLiteral("ok")).toBool()) {
        emit connectorEvent({{QStringLiteral("kind"), QStringLiteral("error")},
                             {QStringLiteral("message"), obj.value(QStringLiteral("error")).toString()}});
        return;
    } else if (tag == QLatin1String("uiSet")) {
        // Local preferences already hold the change; a late answer could undo a newer one.
        if (!obj.value(QStringLiteral("ok")).toBool())
            setNotice(obj.value(QStringLiteral("error")).toString());
        return;
    } else if (tag == QLatin1String("suggest") || tag == QLatin1String("createFolder") || tag.startsWith(QLatin1String("clone#"))) {
        handlePickerAnswer(tag, obj);
        return;
    } else if (tag.startsWith(QLatin1String("voice:"))) {
        emit voiceEvent({{QStringLiteral("kind"), QStringLiteral("reply")},
                         {QStringLiteral("method"), tag.mid(6)},
                         {QStringLiteral("ok"), obj.value(QStringLiteral("ok")).toBool()},
                         {QStringLiteral("error"), obj.value(QStringLiteral("error")).toString()},
                         {QStringLiteral("result"), obj.value(QStringLiteral("result")).toVariant()}});
        return;
    } else if (tag.startsWith(QLatin1String("pilot:"))) {
        emit pilotEvent({{QStringLiteral("kind"), QStringLiteral("reply")},
                         {QStringLiteral("method"), tag.mid(6)},
                         {QStringLiteral("ok"), obj.value(QStringLiteral("ok")).toBool()},
                         {QStringLiteral("error"), obj.value(QStringLiteral("error")).toString()},
                         {QStringLiteral("result"), obj.value(QStringLiteral("result")).toObject().toVariantMap()}});
        return;
    }
    if (!obj.value(QStringLiteral("ok")).toBool()) {
        const QString error = obj.value(QStringLiteral("error")).toString();
        if (tag.startsWith(QLatin1String("auth.")))
            emit authFinished(false, error, false);
        else if (tag == QLatin1String("chat")) {
            setRunning(false);
            setStatus(error);
            if (!m_viewRun.isEmpty()) {
                m_runs.remove(m_viewRun);
                m_viewRun.clear();
                emit liveChatsChanged();
            }
        } else if (tag == QLatin1String("gitAction")) {
            m_gitBusy.clear();
            setGit(m_git);
            emit gitMessage(error, true);
            gitRefresh();
        } else if (tag == QLatin1String("gitAccounts")) {
            emit gitMessage(error, true);
        } else if (tag == QLatin1String("gitDiff") || tag == QLatin1String("gitConflict")) {
            emit gitMessage(error, true);
        } else if (tag == QLatin1String("browser")) {
            m_browserBusy = false;
            m_browserError = error;
            emit browserChanged();
        } else if (tag == QLatin1String("providers")) {
            m_providersLoading = false;
            emit providersChanged();
            setNotice(error);
        } else if (tag == QLatin1String("account") && !m_accountLoaded) {
            // Without an account there is nothing to show: say so, with a way to try again.
            m_bridgeError = QStringLiteral("Could not load your account: %1").arg(error);
            emit bridgeErrorChanged();
        } else if (tag != QLatin1String("background") && tag != QLatin1String("account") && tag != QLatin1String("models") &&
                   tag != QLatin1String("browserPoll") && tag != QLatin1String("browserMouse") &&
                   tag != QLatin1String("browserStream") && tag != QLatin1String("git") &&
                   tag != QLatin1String("sessionSettings") && tag != QLatin1String("projectsCheck")) {
            if (tag == QLatin1String("projectsRecheck")) {
                m_projectsChecking = false;
                emit projectsChanged();
            }
            setNotice(error);
        }
        return;
    }
    if (tag == QLatin1String("providers")) {
        if (!m_demo)
            m_providers = obj.value(QStringLiteral("result")).toArray().toVariantList();
        m_providersLoading = false;
        emit providersChanged();
        emit modelsChanged();
        return;
    }
    if (tag == QLatin1String("probe")) {
        refreshProviders();
        return;
    }
    handleResponse(tag, obj.value(QStringLiteral("result")).toObject());
}

void IpcClient::handleResponse(const QString &tag, const QJsonObject &result) {
    const bool authTag = tag == QLatin1String("auth.login") || tag == QLatin1String("auth.register") ||
                         tag == QLatin1String("auth.magicConsume") || tag == QLatin1String("auth.logout");
    if (tag == QLatin1String("account") || authTag) {
        if (result.value(QStringLiteral("needsSecondFactor")).toBool()) {
            emit authFinished(false, result.value(QStringLiteral("message")).toString(), true);
            return;
        }
        if (m_demo && tag == QLatin1String("account"))
            return;
        applyAccount(result);
        // Signing in from the sign-in page goes straight to the app; it fills in as lists arrive.
        if (authTag && m_signedIn && !m_workspaceReady) {
            m_workspaceReady = true;
            m_startupWaiting.clear();
            updateStartup();
        }
        if (authTag)
            emit authFinished(m_signedIn, QString(), false);
        if (m_signedIn && authTag)
            refresh();
    } else if (tag == QLatin1String("auth.magic")) {
        emit authFinished(true, result.value(QStringLiteral("message")).toString(), false);
    } else if (tag == QLatin1String("search")) {
        // Answers to an older query are dropped; the newest one wins.
        if (result.value(QStringLiteral("query")).toString().trimmed() != m_searchQuery)
            return;
        QVariantMap hits;
        for (const QJsonValue &hit : result.value(QStringLiteral("results")).toArray()) {
            const QJsonObject o = hit.toObject();
            hits.insert(o.value(QStringLiteral("id")).toString(), o.value(QStringLiteral("snippet")).toString());
        }
        m_searchHits = hits;
        emit searchChanged();
    } else if (tag == QLatin1String("models")) {
        if (!m_demo)
            applyModels(result);
    } else if (tag == QLatin1String("settings")) {
        applySettings(result);
    } else if (tag == QLatin1String("ui")) {
        if (m_demo && qEnvironmentVariableIsSet("SERIKA_DEMO_UI"))
            return;
        m_ui = result.toVariantMap();
        emit uiChanged();
        if (!m_draftsLoaded) {
            m_draftsLoaded = true;
            const QJsonDocument doc = QJsonDocument::fromJson(m_ui.value(QStringLiteral("drafts")).toString().toUtf8());
            if (doc.isObject())
                m_drafts = doc.object().toVariantMap();
            emit draftsChanged();
        }
    } else if (tag == QLatin1String("i18n")) {
        applyDictionary(result);
    } else if (tag == QLatin1String("projects") || tag == QLatin1String("projectsCheck") || tag == QLatin1String("projectsRecheck")) {
        if (!m_demo)
            applyProjects(result, tag == QLatin1String("projectsRecheck"));
    } else if (tag == QLatin1String("sessions")) {
        if (!m_demo) {
            m_sessions = result.value(QStringLiteral("sessions")).toArray().toVariantList();
            emit sessionsChanged();
        }
    } else if (tag == QLatin1String("sessionSettings")) {
        applySettings(result.value(QStringLiteral("settings")).toObject());
        m_folderMissing = result.value(QStringLiteral("folderMissing")).toBool();
        m_folderMissingPath = m_folderMissing ? result.value(QStringLiteral("project")).toString() : QString();
        emit activeSessionChanged();
        request(QStringLiteral("projects.list"), {}, QStringLiteral("projects"));
        if (!m_running && !m_queue.isEmpty())
            QTimer::singleShot(200, this, &IpcClient::dispatchQueue);
    } else if (tag == QLatin1String("git")) {
        // An answer for a project you have since left is not this project's state.
        if (result.value(QStringLiteral("project")).toString().isEmpty() || result.value(QStringLiteral("project")).toString() == m_projectPath)
            setGit(result.toVariantMap());
    } else if (tag == QLatin1String("gitAction")) {
        const QString action = m_gitBusy.value(QStringLiteral("action")).toString();
        m_gitBusy.clear();
        setGit(result.value(QStringLiteral("overview")).toObject().toVariantMap());
        if (result.contains(QStringLiteral("accounts"))) {
            m_gitAccounts = result.value(QStringLiteral("accounts")).toObject().toVariantMap();
            emit gitAccountsChanged();
        }
        const QString message = result.value(QStringLiteral("message")).toString();
        emit gitMessage(message.isEmpty() ? QStringLiteral("Done.") : message, false);
        if (action == QLatin1String("switch") || action == QLatin1String("branch.create") || action == QLatin1String("fetch"))
            gitBranchesRefresh();
    } else if (tag.startsWith(QLatin1String("projectDetails:"))) {
        if (result.contains(QStringLiteral("accounts"))) {
            m_gitAccounts = result.value(QStringLiteral("accounts")).toObject().toVariantMap();
            emit gitAccountsChanged();
        }
        emit projectDetailsReady(tag.mid(15), result.toVariantMap());
    } else if (tag.startsWith(QLatin1String("projectInstructions:"))) {
        const QString path = result.value(QStringLiteral("path")).toString();
        QDesktopServices::openUrl(QUrl::fromLocalFile(path));
        projectDetails(tag.mid(20));
    } else if (tag.startsWith(QLatin1String("gitAccountIn:"))) {
        const QString project = tag.mid(13);
        m_gitAccounts = result.value(QStringLiteral("accounts")).toObject().toVariantMap();
        emit gitAccountsChanged();
        if (project == m_projectPath)
            setGit(result.value(QStringLiteral("overview")).toObject().toVariantMap());
        projectDetails(project);
    } else if (tag.startsWith(QLatin1String("gitRemoteAuth:"))) {
        const QString project = tag.mid(14);
        if (result.contains(QStringLiteral("accounts"))) {
            m_gitAccounts = result.value(QStringLiteral("accounts")).toObject().toVariantMap();
            emit gitAccountsChanged();
        }
        emit gitRemoteAuthReady(project, result.toVariantMap());
        projectDetails(project);
        if (project == m_projectPath)
            gitRefresh();
    } else if (tag == QLatin1String("gitBranches")) {
        m_gitBranches = result.value(QStringLiteral("branches")).toArray().toVariantList();
        emit gitBranchesChanged();
    } else if (tag == QLatin1String("gitAccounts")) {
        m_gitAccounts = result.toVariantMap();
        emit gitAccountsChanged();
    } else if (tag == QLatin1String("gitConflict")) {
        emit gitConflictReady(result.value(QStringLiteral("path")).toString(), result.toVariantMap());
    } else if (tag == QLatin1String("gitDiff")) {
        const QString key = result.contains(QStringLiteral("hash")) ? result.value(QStringLiteral("hash")).toString()
                          : result.contains(QStringLiteral("index")) ? QStringLiteral("stash:%1").arg(result.value(QStringLiteral("index")).toInt())
                          : QStringLiteral("file:") + result.value(QStringLiteral("path")).toString();
        QVariantList files;
        if (result.contains(QStringLiteral("files")))
            files = result.value(QStringLiteral("files")).toArray().toVariantList();
        else
            files.append(QVariantMap{{QStringLiteral("path"), result.value(QStringLiteral("path")).toString()},
                                     {QStringLiteral("diff"), result.value(QStringLiteral("diff")).toString()}});
        emit gitDiffReady(key, files);
    } else if (tag == QLatin1String("session")) {
        // Another chat is loading: one still running on screen carries on in the background.
        const QString incoming = result.value(QStringLiteral("id")).toString();
        if (!m_viewRun.isEmpty()) {
            if (incoming == m_activeSession && m_running)
                return;
            detachView();
        }
        applySettings(result.value(QStringLiteral("settings")).toObject());
        m_view->replaceAll(result.value(QStringLiteral("turns")).toArray().toVariantList());
        m_diffs = result.value(QStringLiteral("diffs")).toArray().toVariantList();
        m_activeSession = result.value(QStringLiteral("id")).toString();
        setPersona(result.value(QStringLiteral("persona")).toObject().toVariantMap());
        m_folderMissing = result.value(QStringLiteral("folderMissing")).toBool();
        m_folderMissingPath = m_folderMissing ? result.value(QStringLiteral("project")).toString() : QString();
        emit activeSessionChanged();
        emit diffsChanged();
        emit turnsReloaded();
        emit composerFill(m_drafts.value(m_activeSession).toMap().value(QStringLiteral("text")).toString());
        request(QStringLiteral("projects.list"), {}, QStringLiteral("projects"));
        request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
        m_agents.clear();
        emit agentsChanged();
        request(QStringLiteral("sessions.children"), {{QStringLiteral("id"), m_activeSession}}, QStringLiteral("agents"));
    } else if (tag == QLatin1String("terminalOpen")) {
        QVariantMap row = result.toVariantMap();
        row.insert(QStringLiteral("running"), false);
        row.insert(QStringLiteral("exited"), false);
        m_terminals.append(row);
        emit terminalsChanged();
    } else if (tag == QLatin1String("remote")) {
        if (m_demo)
            return;
        m_remote = result.toVariantMap();
        emit remoteChanged();
    } else if (tag == QLatin1String("mcp") || tag == QLatin1String("connectors")) {
        m_mcp = result.toVariantMap();
        if (m_demo)
            m_mcp.insert(QStringLiteral("servers"), demoConnectors());
        emit mcpChanged();
        if (tag == QLatin1String("connectors"))
            emit connectorEvent({{QStringLiteral("kind"), QStringLiteral("done")},
                                 {QStringLiteral("focus"), m_mcp.value(QStringLiteral("focus"))},
                                 {QStringLiteral("imported"), m_mcp.value(QStringLiteral("imported"))}});
    } else if (tag == QLatin1String("connectorImports")) {
        emit connectorEvent({{QStringLiteral("kind"), QStringLiteral("imports")},
                             {QStringLiteral("candidates"), result.value(QStringLiteral("candidates")).toArray().toVariantList()}});
    } else if (tag == QLatin1String("skills")) {
        m_skills = result.value(QStringLiteral("skills")).toArray().toVariantList();
        emit skillsChanged();
    } else if (tag == QLatin1String("browserCopy")) {
        const QString text = result.value(QStringLiteral("text")).toString();
        if (!text.isEmpty())
            copyText(text);
        // Cut: the text is on the clipboard, now remove it from the field.
        if (std::exchange(m_cutPending, false) && !text.isEmpty())
            browserKey(QStringLiteral("backspace"), QString(), 0);
    } else if (tag == QLatin1String("browserDetect")) {
        m_browserInstalls = result.toVariantMap();
        emit browserInstallsChanged();
    } else if (tag == QLatin1String("agents")) {
        m_agents = result.value(QStringLiteral("agents")).toArray().toVariantList();
        emit agentsChanged();
    } else if (tag == QLatin1String("turnAction")) {
        const QString action = m_turnAction;
        m_turnAction.clear();
        handleResponse(QStringLiteral("session"), result.value(QStringLiteral("session")).toObject());
        const QString prompt = result.value(QStringLiteral("prompt")).toString();
        const QVariantList files = result.value(QStringLiteral("attachments")).toArray().toVariantList();
        if (action == QLatin1String("edit")) {
            m_attachments = files;
            emit attachmentsChanged();
            emit composerFill(prompt);
        } else if (action == QLatin1String("retry")) {
            startSend(prompt, files);
        } else {
            const int restored = result.value(QStringLiteral("restored")).toInt();
            setNotice(restored > 0 ? QStringLiteral("Rewound. %1 file(s) restored.").arg(restored) : QStringLiteral("Rewound."));
        }
    } else if (tag == QLatin1String("background")) {
        m_artUrl = result.value(QStringLiteral("url")).toString();
        m_artArtist = result.value(QStringLiteral("artist")).toString();
        emit artChanged();
    } else if (tag == QLatin1String("browser")) {
        applyFrame(result);
    } else if (tag == QLatin1String("browserPoll")) {
        // A background refresh must not end a navigation that is still running.
        const bool busy = m_browserBusy;
        applyFrame(result);
        m_browserBusy = busy;
    } else if (tag == QLatin1String("attachments")) {
        const QVariantList added = result.value(QStringLiteral("attachments")).toArray().toVariantList();
        for (const QVariant &item : added)
            m_attachments.append(item);
        if (!added.isEmpty())
            emit attachmentsChanged();
        QStringList problems;
        for (const QJsonValue &error : result.value(QStringLiteral("errors")).toArray())
            problems << error.toString();
        if (!problems.isEmpty())
            setNotice(problems.join(QLatin1Char('\n')));
    } else if (tag == QLatin1String("update")) {
        m_updateInfo = result.toVariantMap();
        emit updateInfoChanged();
    } else if (tag == QLatin1String("mutated")) {
        request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
        request(QStringLiteral("projects.list"), {}, QStringLiteral("projects"));
    }
}

void IpcClient::applyFrame(const QJsonObject &frame) {
    if (frame.contains(QStringLiteral("unchanged")))
        return;
    if (frame.value(QStringLiteral("running")).toBool(true) == false) {
        m_browserBusy = false;
        applyLoad(false, 0);
        if (!m_browser.isEmpty() || !m_browserImage.isEmpty()) {
            m_browser.clear();
            m_browserImage.clear();
            emit browserChanged();
            emit browserImageChanged();
        }
        return;
    }
    QVariantMap map = frame.toVariantMap();
    // Remember when the agent last acted, so the panel can show that Serika is browsing.
    if (frame.value(QStringLiteral("agent")).toBool())
        map.insert(QStringLiteral("agentAt"), QDateTime::currentMSecsSinceEpoch());
    else if (m_browser.contains(QStringLiteral("agentAt")))
        map.insert(QStringLiteral("agentAt"), m_browser.value(QStringLiteral("agentAt")));
    const QString image = frame.value(QStringLiteral("image")).toString();
    // While the live picture runs it is sharper (device pixels) and newer than a screenshot.
    if (!image.isEmpty() && (!m_browserStreaming || m_browserImage.isEmpty()))
        setBrowserFrame(image);
    // A frame without a picture (streaming, or a quick tab switch) keeps the last one.
    map.insert(QStringLiteral("imageUrl"), m_browserImage);
    map.insert(QStringLiteral("running"), true);
    map.remove(QStringLiteral("image"));
    map.remove(QStringLiteral("event"));
    const bool tabChanged = map.value(QStringLiteral("activeTab")) != m_browser.value(QStringLiteral("activeTab"));
    m_browser = map;
    m_browserBusy = false;
    m_browserError.clear();
    emit browserChanged();
    // The page's own loading state; a switch to another tab takes that tab's.
    const bool loading = frame.value(QStringLiteral("loading")).toBool();
    if (loading != m_browserLoading || tabChanged)
        applyLoad(loading, loading ? qMax(m_browserProgress, 0.12) : 1.0);
}

void IpcClient::applyLoad(bool loading, double progress) {
    if (loading == m_browserLoading && qFuzzyCompare(progress + 1, m_browserProgress + 1))
        return;
    // Progress only moves forward within one load.
    if (loading && m_browserLoading)
        progress = qMax(progress, m_browserProgress);
    m_browserLoading = loading;
    m_browserProgress = qBound(0.0, progress, 1.0);
    emit browserLoadChanged();
}

void IpcClient::queueFrame(const QByteArray &line) {
    // Only the newest waiting frame matters: a slow decode drops the ones in between.
    m_pendingFrame = line;
    if (!m_decoding)
        decodeNext();
}

void IpcClient::decodeNext() {
    if (m_pendingFrame.isEmpty()) {
        m_decoding = false;
        return;
    }
    m_decoding = true;
    const QByteArray line = std::exchange(m_pendingFrame, QByteArray());
    m_decodePool.start([this, line]() {
        QImage image;
        const QJsonObject obj = QJsonDocument::fromJson(line).object();
        const QByteArray data = QByteArray::fromBase64(obj.value(QStringLiteral("image")).toString().toLatin1());
        image.loadFromData(data, "JPEG");
        if (!image.isNull())
            image = image.convertToFormat(QImage::Format_RGB32);
        QMetaObject::invokeMethod(
            this,
            [this, image]() {
                // A broken frame keeps the last good one on screen; a closed browser shows none.
                if (!image.isNull() && m_browserStreaming && m_browser.value(QStringLiteral("running")).toBool()) {
                    m_frames->set(image);
                    // A new name each time, or the Image would think nothing changed.
                    m_browserImage = QStringLiteral("image://browser/%1").arg(++m_frameSerial);
                    emit browserImageChanged();
                }
                decodeNext();
            },
            Qt::QueuedConnection);
    });
}

void IpcClient::setBrowserFrame(const QString &base64) {
    QImage image;
    if (!image.loadFromData(QByteArray::fromBase64(base64.toLatin1())))
        return; // a broken frame keeps the last good one on screen
    m_frames->set(image);
    // A new name each time, or the Image would think nothing changed.
    m_browserImage = QStringLiteral("image://browser/%1").arg(++m_frameSerial);
    emit browserImageChanged();
}

// Keep one row per changed file, and link the change to the edit tool that made it, so its
// card can open the diff.
static void mergeDiff(QVariantList &diffs, TurnModel *model, const QJsonObject &obj) {
    const QString path = obj.value(QStringLiteral("path")).toString();
    const QVariantMap item{{QStringLiteral("path"), path}, {QStringLiteral("diff"), obj.value(QStringLiteral("diff")).toString()}};
    bool replaced = false;
    for (QVariant &existing : diffs) {
        if (existing.toMap().value(QStringLiteral("path")).toString() == path) {
            existing = item;
            replaced = true;
            break;
        }
    }
    if (!replaced)
        diffs.append(item);
    int row = -1;
    if (Turn *turn = model->lastAssistant(&row)) {
        for (int i = int(turn->tools.size()) - 1; i >= 0; --i) {
            QVariantMap tool = turn->tools.at(i).toMap();
            if (isEditTool(tool.value(QStringLiteral("name")).toString()) && !tool.contains(QStringLiteral("diffPath"))) {
                tool.insert(QStringLiteral("diffPath"), path);
                turn->tools[i] = tool;
                model->changed(row, {TurnModel::ToolsRole});
                break;
            }
        }
    }
}

// One row per sub-agent, updated in place. True when this one is new.
static bool mergeAgent(QVariantList &agents, const QJsonObject &obj) {
    QVariantMap row = obj.toVariantMap();
    row.remove(QStringLiteral("event"));
    row.remove(QStringLiteral("runId"));
    const QString id = row.value(QStringLiteral("id")).toString();
    if (row.value(QStringLiteral("status")).toString() != QLatin1String("running"))
        row.insert(QStringLiteral("endedAt"), QDateTime::currentMSecsSinceEpoch());
    for (QVariant &item : agents) {
        QVariantMap map = item.toMap();
        if (map.value(QStringLiteral("id")).toString() == id) {
            row.insert(QStringLiteral("startedAt"), map.value(QStringLiteral("startedAt")));
            item = row;
            return false;
        }
    }
    row.insert(QStringLiteral("startedAt"), QDateTime::currentMSecsSinceEpoch());
    agents.append(row);
    return true;
}

// Text for a new round of the same reply: keep rounds apart with a blank line. A round that
// picks up a reply that was cut off ("turn N continued") goes on in the same sentence.
static void nextRound(TurnModel *model, const QString &status) {
    int row = -1;
    if (Turn *turn = model->lastAssistant(&row)) {
        const bool continued = status.endsWith(QLatin1String("continued"));
        if (!continued && !turn->raw.trimmed().isEmpty())
            turn->raw += QStringLiteral("\n\n");
        if (!turn->reasoning.trimmed().isEmpty())
            turn->reasoning += QStringLiteral("\n\n");
        turn->roundStart = int(turn->raw.size());
        turn->reasoningStart = int(turn->reasoning.size());
        turn->content = TurnModel::stripToolFences(turn->raw);
        model->changed(row, {TurnModel::ContentRole, TurnModel::ReasoningRole});
    }
}

// The model call failed part-way and is asked again: take back what this round wrote,
// so the new answer does not land after half of the old one.
static void resetRound(TurnModel *model) {
    int row = -1;
    if (Turn *turn = model->lastAssistant(&row)) {
        turn->raw.truncate(qMin(turn->roundStart, int(turn->raw.size())));
        turn->reasoning.truncate(qMin(turn->reasoningStart, int(turn->reasoning.size())));
        turn->content = TurnModel::stripToolFences(turn->raw);
        turn->shown = -1;
        model->changed(row, {TurnModel::ContentRole, TurnModel::ReasoningRole, TurnModel::StreamingRole});
    }
}

static void appendStream(TurnModel *model, const QString &event, const QString &text) {
    model->stream(event != QLatin1String("chunk"), text);
}

static void setToolOutput(TurnModel *model, const QJsonObject &obj) {
    int row = -1;
    Turn *turn = model->lastAssistant(&row);
    if (!turn)
        return;
    const QString id = obj.value(QStringLiteral("id")).toString();
    for (int i = 0; i < turn->tools.size(); ++i) {
        QVariantMap tool = turn->tools.at(i).toMap();
        if (tool.value(QStringLiteral("id")).toString() == id) {
            tool.insert(QStringLiteral("output"), obj.value(QStringLiteral("text")).toString());
            turn->tools[i] = tool;
            model->changed(row, {TurnModel::ToolsRole});
            return;
        }
    }
}

static void insertHandoff(TurnModel *model, const QJsonObject &obj) {
    Turn marker;
    marker.role = QStringLiteral("switch");
    marker.switchFrom = obj.value(QStringLiteral("from")).toString();
    marker.switchTo = obj.value(QStringLiteral("to")).toString();
    marker.content = QString::number(obj.value(QStringLiteral("messages")).toInt());
    int row = -1;
    Turn *reply = model->lastAssistant(&row);
    if (reply && reply->streaming)
        model->insert(row, marker);
    else
        model->append(marker);
}

void IpcClient::handleEvent(const QJsonObject &obj) {
    const QString event = obj.value(QStringLiteral("event")).toString();
    if (event == QLatin1String("runs")) {
        emit liveChatsChanged();
        return;
    }
    // Serika Pilot draws from these (pilot.cpp): state, rings, annotations, approvals.
    if (event == QLatin1String("pilot")) {
        emit pilotEvent(obj.toVariantMap());
        return;
    }
    if (event == QLatin1String("voice")) {
        emit voiceEvent(obj.toVariantMap());
        return;
    }
    // Remote sessions: the connection, chats the web started or stopped, approvals answered there.
    if (event == QLatin1String("remote")) {
        m_remote = obj.toVariantMap();
        m_remote.remove(QStringLiteral("event"));
        emit remoteChanged();
        return;
    }
    if (event == QLatin1String("remoteRun")) {
        adoptRemoteRun(obj);
        return;
    }
    if (event == QLatin1String("remoteSession") || event == QLatin1String("remoteShared")
        || event == QLatin1String("remoteStopped")) {
        if (event == QLatin1String("remoteSession"))
            setNotice(QStringLiteral("A chat from serika.dev is here: %1").arg(obj.value(QStringLiteral("title")).toString()));
        request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
        return;
    }
    if (event == QLatin1String("approvalResolved")) {
        const QString id = obj.value(QStringLiteral("id")).toString();
        if (m_approval.value(QStringLiteral("id")).toString() == id) {
            m_approval.clear();
            emit approvalChanged();
        }
        for (LiveRun &run : m_runs)
            if (run.approval.value(QStringLiteral("id")).toString() == id)
                run.approval.clear();
        emit liveChatsChanged();
        return;
    }
    // Fresh lists that arrive after a quick answer from the saved ones.
    if (event == QLatin1String("models")) {
        if (!m_demo)
            applyModels(obj);
        return;
    }
    if (event == QLatin1String("cloneProgress")) {
        if (obj.value(QStringLiteral("id")).toString() == m_cloneState.value(QStringLiteral("id")).toString()
            && m_cloneState.value(QStringLiteral("running")).toBool())
            setCloneState({{QStringLiteral("phase"), obj.value(QStringLiteral("phase")).toString()},
                           {QStringLiteral("percent"), obj.value(QStringLiteral("percent")).toInt(-1)},
                           {QStringLiteral("overall"), obj.value(QStringLiteral("overall")).toDouble()},
                           {QStringLiteral("line"), obj.value(QStringLiteral("line")).toString()}});
        return;
    }
    // A connector's sign-in: open the provider's page in the user's own browser.
    if (event == QLatin1String("connectorAuth")) {
        const QUrl url(obj.value(QStringLiteral("url")).toString());
        if (url.scheme() == QLatin1String("https") || url.scheme() == QLatin1String("http"))
            QDesktopServices::openUrl(url);
        emit connectorEvent({{QStringLiteral("kind"), QStringLiteral("auth")}, {QStringLiteral("name"), obj.value(QStringLiteral("name")).toString()}});
        mcpRefresh();
        return;
    }
    if (event == QLatin1String("connectors")) {
        emit connectorEvent(obj.toVariantMap());
        mcpRefresh();
        return;
    }
    if (event == QLatin1String("gitAccounts")) {
        m_gitAccounts = obj.toVariantMap();
        m_gitAccounts.remove(QStringLiteral("event"));
        emit gitAccountsChanged();
        return;
    }
    // Events of a chat that is not on screen go to that chat's own state.
    static const QSet<QString> perChat{QStringLiteral("started"), QStringLiteral("status"), QStringLiteral("chunk"),
                                       QStringLiteral("reasoning"), QStringLiteral("tool"), QStringLiteral("toolOutput"),
                                       QStringLiteral("approval"), QStringLiteral("diff"), QStringLiteral("subagent"),
                                       QStringLiteral("handoff"), QStringLiteral("completed"), QStringLiteral("failed"),
                                       QStringLiteral("cancelled"), QStringLiteral("reset")};
    const QString runId = obj.value(QStringLiteral("runId")).toString();
    if (!runId.isEmpty() && runId != m_viewRun && perChat.contains(event)) {
        auto it = m_runs.find(runId);
        if (it != m_runs.end() && it->stopped) {
            // You pressed Stop on this one. Its last words must not land in the next reply,
            // which may already be streaming into the same view.
            if (event == QLatin1String("completed") || event == QLatin1String("failed") || event == QLatin1String("cancelled")) {
                if (it->model && it->model != m_view)
                    it->model->deleteLater();
                m_runs.erase(it);
                emit liveChatsChanged();
                request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
            }
        } else if (it != m_runs.end())
            handleBackgroundEvent(*it, event, obj);
        else if (event == QLatin1String("completed") || event == QLatin1String("failed") || event == QLatin1String("cancelled"))
            request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
        return;
    }
    if (event == QLatin1String("started")) {
        m_activeSession = obj.value(QStringLiteral("sessionId")).toString();
        if (m_runs.contains(m_viewRun))
            m_runs[m_viewRun].sessionId = m_activeSession;
        emit activeSessionChanged();
        emit liveChatsChanged();
        request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
        m_roundsSeen = 0;
        // Stop already froze this turn. A late start must not bring the dots back.
        if (!m_stopping) {
            setRunning(true);
            beginAssistantTurn();
        }
    } else if (event == QLatin1String("status")) {
        if (m_stopping)
            return;
        const QString text = obj.value(QStringLiteral("text")).toString();
        if (text.startsWith(QLatin1String("turn "))) {
            ++m_roundsSeen;
            if (m_roundsSeen > 1)
                nextRound(m_view, text);
        } else if (text.contains(QLatin1String("needed approval"))) {
            setNotice(text);
        }
    } else if (event == QLatin1String("chunk") || event == QLatin1String("reasoning")) {
        if (!m_stopping) {
            appendStream(m_view, event, obj.value(QStringLiteral("text")).toString());
            if (event == QLatin1String("chunk"))
                emit assistantStreamed();
        }
    } else if (event == QLatin1String("reset")) {
        if (!m_stopping) {
            resetRound(m_view);
            emit assistantStreamed();
        }
    } else if (event == QLatin1String("tool")) {
        if (!m_stopping)
            updateTool(obj, m_view);
    } else if (event == QLatin1String("toolOutput")) {
        if (!m_stopping)
            setToolOutput(m_view, obj);
    } else if (event == QLatin1String("approval")) {
        m_approval = obj.toVariantMap();
        emit approvalChanged();
        emit liveChatsChanged();
    } else if (event == QLatin1String("diff")) {
        mergeDiff(m_diffs, m_view, obj);
        emit diffsChanged();
    } else if (event == QLatin1String("browser")) {
        applyFrame(obj);
        emit browserActivity();
    } else if (event == QLatin1String("browserImage")) {
        setBrowserFrame(obj.value(QStringLiteral("image")).toString());
    } else if (event == QLatin1String("browserLoad")) {
        // Loading progress straight from the browser's events, per tab.
        const QString tab = obj.value(QStringLiteral("tab")).toString();
        const bool loading = obj.value(QStringLiteral("loading")).toBool();
        QVariantList tabs = m_browser.value(QStringLiteral("tabs")).toList();
        bool changed = false;
        for (QVariant &item : tabs) {
            QVariantMap row = item.toMap();
            if (row.value(QStringLiteral("id")).toString() == tab && row.value(QStringLiteral("loading")).toBool() != loading) {
                row.insert(QStringLiteral("loading"), loading);
                item = row;
                changed = true;
            }
        }
        if (changed) {
            m_browser.insert(QStringLiteral("tabs"), tabs);
            emit browserChanged();
        }
        if (tab == m_browser.value(QStringLiteral("activeTab")).toString())
            applyLoad(loading, obj.value(QStringLiteral("progress")).toDouble());
    } else if (event == QLatin1String("browserState")) {
        // The page committed, changed its title, or opened a popup. A tab action on its way
        // will describe the browser itself, so this one would only undo what it shows.
        if (!m_browserInFlight && m_browserQueue.isEmpty()) {
            const bool busy = m_browserBusy;
            const QString error = m_browserError;   // a failed address stays on screen
            applyFrame(obj);
            m_browserBusy = busy;
            if (!error.isEmpty() && m_browserError != error) {
                m_browserError = error;
                emit browserChanged();
            }
        }
    } else if (event == QLatin1String("browserCursor")) {
        const QString cursor = obj.value(QStringLiteral("cursor")).toString();
        if (cursor != m_browserCursor) {
            m_browserCursor = cursor;
            emit browserCursorChanged();
        }
    } else if (event == QLatin1String("terminal")) {
        const QString id = obj.value(QStringLiteral("id")).toString();
        const QString kind = obj.value(QStringLiteral("kind")).toString();
        if (kind == QLatin1String("output")) {
            const QString text = obj.value(QStringLiteral("text")).toString();
            QString &buffer = m_termText[id];
            buffer.append(text);
            if (buffer.size() > 400000)
                buffer.remove(0, buffer.size() - 300000);
            emit terminalOutput(id, text, obj.value(QStringLiteral("error")).toBool());
        } else if (kind == QLatin1String("done")) {
            updateTerminal(id, {{QStringLiteral("running"), false}, {QStringLiteral("cwd"), obj.value(QStringLiteral("cwd")).toString()},
                                {QStringLiteral("lastCode"), obj.value(QStringLiteral("code")).toInt()}});
            emit terminalDone(id, obj.value(QStringLiteral("code")).toInt());
        } else if (kind == QLatin1String("exit")) {
            updateTerminal(id, {{QStringLiteral("running"), false}, {QStringLiteral("exited"), true}});
        }
    } else if (event == QLatin1String("subagent")) {
        if (mergeAgent(m_agents, obj))
            emit panelRequested(QStringLiteral("agents"));
        emit agentsChanged();
    } else if (event == QLatin1String("handoff")) {
        // Show where the chat moved to another model, just above the reply it is writing.
        insertHandoff(m_view, obj);
    } else if (event == QLatin1String("providerUsage")) {
        const QString provider = obj.value(QStringLiteral("provider")).toString();
        for (QVariant &row : m_providers) {
            QVariantMap map = row.toMap();
            if (map.value(QStringLiteral("id")).toString() == provider) {
                map.insert(QStringLiteral("usage"), obj.value(QStringLiteral("usage")).toObject().toVariantMap());
                row = map;
                break;
            }
        }
        emit providersChanged();
    } else if (event == QLatin1String("completed") || event == QLatin1String("failed") || event == QLatin1String("cancelled")) {
        m_stopping = false;
        if (event == QLatin1String("completed")) {
            const QString id = obj.value(QStringLiteral("sessionId")).toString();
            if (!id.isEmpty() && id != m_activeSession) {
                m_activeSession = id;
                emit activeSessionChanged();
            }
            // You watched it finish, so the reply is not "new".
            markSeen(m_activeSession);
            setStatus(QString());
        } else if (event == QLatin1String("failed")) {
            setStatus(obj.value(QStringLiteral("message")).toString());
        }
        setRunning(false);
        emit assistantFinished(event == QLatin1String("completed"));
        if (!m_viewRun.isEmpty()) {
            m_runs.remove(m_viewRun);   // its model stays on screen
            m_viewRun.clear();
            emit liveChatsChanged();
        }
        // Queued messages go out after a reply; a failure or Stop holds them until you resume.
        if (!m_queue.isEmpty()) {
            if (event == QLatin1String("completed") || m_sendNowPending)
                QTimer::singleShot(200, this, &IpcClient::dispatchQueue);
            else
                pauseQueue();
        }
        m_sendNowPending = false;
        if (!m_approval.isEmpty()) {
            m_approval.clear();
            emit approvalChanged();
        }
        request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
        request(QStringLiteral("projects.list"), {}, QStringLiteral("projects"));
        request(QStringLiteral("account"), {}, QStringLiteral("account"));
    }
}

QString IpcClient::lastAssistantText() {
    const Turn *turn = m_view->lastAssistant();
    return turn ? turn->content : QString();
}

void IpcClient::beginAssistantTurn() {
    ++m_assistantSerial;
    Turn turn;
    turn.role = QStringLiteral("assistant");
    turn.model = m_selectedModel;
    turn.streaming = true;
    m_view->append(turn);
}

void IpcClient::setRunning(bool on) {
    if (!on) {
        m_view->showAll();
        int row = -1;
        if (Turn *turn = m_view->lastAssistant(&row)) {
            if (turn->streaming) {
                turn->streaming = false;
                m_view->changed(row, {TurnModel::StreamingRole});
            }
        }
    }
    if (m_running == on)
        return;
    m_running = on;
    emit runningChanged();
}

void IpcClient::setStatus(const QString &text) {
    if (m_status == text)
        return;
    m_status = text;
    emit statusChanged();
}

void IpcClient::setNotice(const QString &text) {
    m_notice = text;
    emit noticeChanged();
}

void IpcClient::updateTool(const QJsonObject &obj, TurnModel *model) {
    int row = -1;
    Turn *turn = model->lastAssistant(&row);
    if (!turn)
        return;
    const QString id = obj.value(QStringLiteral("id")).toString();
    const QString phase = obj.value(QStringLiteral("phase")).toString();
    const QString name = obj.value(QStringLiteral("name")).toString();
    int index = -1;
    for (int i = 0; i < turn->tools.size(); ++i) {
        if (turn->tools.at(i).toMap().value(QStringLiteral("id")).toString() == id) {
            index = i;
            break;
        }
    }
    QVariantMap tool = index >= 0 ? turn->tools.at(index).toMap() : QVariantMap{{QStringLiteral("id"), id}};
    tool.insert(QStringLiteral("name"), name);
    if (phase == QLatin1String("requested")) {
        if (!tool.contains(QStringLiteral("state")))
            tool.insert(QStringLiteral("state"), QStringLiteral("pending"));
        const QString detail = toolDetail(obj.value(QStringLiteral("arguments")).toString());
        if (!detail.isEmpty())
            tool.insert(QStringLiteral("summary"), detail);
    } else if (phase == QLatin1String("start")) {
        tool.insert(QStringLiteral("state"), QStringLiteral("running"));
        if (name.startsWith(QLatin1String("browser_")))
            emit browserActivity();
    } else if (phase == QLatin1String("done")) {
        tool.insert(QStringLiteral("state"), obj.value(QStringLiteral("ok")).toBool() ? QStringLiteral("ok") : QStringLiteral("failed"));
        const QString result = obj.value(QStringLiteral("summary")).toString().section(QLatin1Char('\n'), 0, 0);
        if (!result.isEmpty())
            tool.insert(QStringLiteral("result"), result);
    }
    if (index >= 0)
        turn->tools[index] = tool;
    else {
        // Where the reply had got to when this tool ran, so it sits in the text
        // instead of in a pile at the top.
        tool.insert(QStringLiteral("at"), int(turn->content.size()));
        turn->tools.append(tool);
    }
    model->changed(row, {TurnModel::ToolsRole});
}

void IpcClient::applyAccount(const QJsonObject &result) {
    m_accountLoaded = true;
    m_signedIn = result.value(QStringLiteral("signedIn")).toBool();
    m_username = result.value(QStringLiteral("username")).toString();
    m_email = result.value(QStringLiteral("email")).toString();
    m_plan = result.value(QStringLiteral("plan")).toString();
    m_isPremium = result.value(QStringLiteral("isPremium")).toBool();
    m_periodEnd = result.value(QStringLiteral("periodEnd")).toString();
    m_avatarUrl = result.value(QStringLiteral("avatar")).toString();
    m_sessionPercent = result.value(QStringLiteral("sessionPercent")).toDouble();
    m_sessionResetsAt = result.value(QStringLiteral("sessionResetsAt")).toString();
    m_weeklyPercent = result.value(QStringLiteral("weeklyPercent")).toDouble();
    m_sessionUsed = result.value(QStringLiteral("sessionUsed")).toDouble(-1);
    m_sessionLimit = result.value(QStringLiteral("sessionLimit")).toDouble(-1);
    m_weeklyUsed = result.value(QStringLiteral("weeklyUsed")).toDouble(-1);
    m_weeklyLimit = result.value(QStringLiteral("weeklyLimit")).toDouble(-1);
    m_weeklyResetsAt = result.value(QStringLiteral("weeklyResetsAt")).toString();
    if (!m_signedIn) {
        // Signing in again waits for the new account's lists like a fresh start.
        m_workspaceReady = false;
        m_view->clear();
        m_sessions.clear();
        m_projects.clear();
        m_diffs.clear();
        m_activeSession.clear();
        emit sessionsChanged();
        emit projectsChanged();
        emit diffsChanged();
        emit activeSessionChanged();
    }
    emit accountChanged();
}

void IpcClient::applyModels(const QJsonObject &result) {
    m_freeModels = result.value(QStringLiteral("free")).toArray().toVariantList();
    m_premiumModels = result.value(QStringLiteral("premium")).toArray().toVariantList();
    if (result.contains(QStringLiteral("providers"))) {
        m_providers = result.value(QStringLiteral("providers")).toArray().toVariantList();
        emit providersChanged();
    }
    const QString selected = result.value(QStringLiteral("selected")).toString();
    if (!selected.isEmpty() && !(m_demo && qEnvironmentVariableIsSet("SERIKA_DEMO_MODEL")))
        m_selectedModel = selected;
    emit modelsChanged();
}

void IpcClient::applySettings(const QJsonObject &result) {
    if (result.isEmpty())
        return;
    const QString oldProject = m_projectPath;
    m_settings = result.toVariantMap();
    const QString locale = result.value(QStringLiteral("locale")).toString(QStringLiteral("en"));
    const bool localeChanged = locale != m_locale || m_strings.isEmpty();
    m_locale = locale;
    m_theme = result.value(QStringLiteral("theme")).toString(QStringLiteral("dark"));
    m_projectName = result.value(QStringLiteral("projectName")).toString();
    m_projectPath = result.value(QStringLiteral("project")).toString();
    m_version = result.value(QStringLiteral("version")).toString();
    const QString model = result.value(QStringLiteral("model")).toString();
    if (!model.isEmpty() && model != m_selectedModel && !(m_demo && qEnvironmentVariableIsSet("SERIKA_DEMO_MODEL"))) {
        m_selectedModel = model;
        emit modelsChanged();
    }
    emit settingsChanged();
    if (localeChanged)
        request(QStringLiteral("i18n"), {{QStringLiteral("locale"), locale}}, QStringLiteral("i18n"));
    if (oldProject != m_projectPath && !m_demo)
        request(QStringLiteral("projects.list"), {}, QStringLiteral("projects"));
}

void IpcClient::applyDictionary(const QJsonObject &result) {
    m_strings = result.value(QStringLiteral("strings")).toObject().toVariantMap();
    m_locales = result.value(QStringLiteral("locales")).toArray().toVariantList();
    emit stringsChanged();
}

QString IpcClient::modelName(const QString &id) const {
    if (id.isEmpty())
        return {};
    const auto scan = [&id](const QVariantList &rows) -> QString {
        for (const QVariant &row : rows) {
            const QVariantMap map = row.toMap();
            if (map.value(QStringLiteral("id")).toString() == id)
                return map.value(QStringLiteral("name")).toString();
        }
        return {};
    };
    QString name = scan(m_freeModels);
    if (name.isEmpty())
        name = scan(m_premiumModels);
    for (const QVariant &provider : m_providers) {
        if (!name.isEmpty())
            break;
        const QVariantMap map = provider.toMap();
        name = scan(map.value(QStringLiteral("models")).toList());
        if (name.startsWith(QLatin1String("Default")))
            name = map.value(QStringLiteral("name")).toString();
    }
    if (!name.isEmpty())
        return name;
    // claude-code/sonnet → Claude Code · sonnet
    if (id.startsWith(QLatin1String("claude-code/")))
        return QStringLiteral("Claude Code · ") + id.mid(12);
    if (id.startsWith(QLatin1String("codex/")))
        return QStringLiteral("Codex · ") + id.mid(6);
    if (id.startsWith(QLatin1String("antigravity/")))
        return QStringLiteral("Antigravity · ") + id.mid(12);
    return id.section(QLatin1Char('/'), -1);
}

/// Show a file in the system file manager, selected where the platform allows it.
void IpcClient::revealFile(const QString &path) {
    const QFileInfo info(path);
#ifdef Q_OS_WIN
    QProcess::startDetached(QStringLiteral("explorer.exe"), {QStringLiteral("/select,") + QDir::toNativeSeparators(info.absoluteFilePath())});
#elif defined(Q_OS_MACOS)
    QProcess::startDetached(QStringLiteral("open"), {QStringLiteral("-R"), info.absoluteFilePath()});
#else
    QDesktopServices::openUrl(QUrl::fromLocalFile(info.absolutePath()));
#endif
}

QString IpcClient::lastReplyModel() const {
    const QList<Turn> &turns = m_view->turns();
    for (int i = int(turns.size()) - 1; i >= 0; --i) {
        if (turns[i].role == QLatin1String("assistant") && !turns[i].model.isEmpty())
            return turns[i].model;
    }
    return {};
}

QString IpcClient::selectedModelName() const {
    const auto scan = [this](const QVariantList &rows) -> QString {
        for (const QVariant &row : rows) {
            const QVariantMap map = row.toMap();
            if (map.value(QStringLiteral("id")).toString() == m_selectedModel)
                return map.value(QStringLiteral("name")).toString();
        }
        return {};
    };
    QString name = scan(m_freeModels);
    if (name.isEmpty())
        name = scan(m_premiumModels);
    if (name.isEmpty()) {
        for (const QVariant &provider : m_providers) {
            name = scan(provider.toMap().value(QStringLiteral("models")).toList());
            if (!name.isEmpty())
                break;
        }
    }
    if (!name.isEmpty())
        return name;
    return m_selectedModel == QLatin1String("openrouter/free") ? QStringLiteral("openrouter Free") : m_selectedModel;
}

QString IpcClient::selectedProvider() const {
    if (m_selectedModel.startsWith(QLatin1String("claude-code/")))
        return QStringLiteral("claude");
    if (m_selectedModel.startsWith(QLatin1String("codex/")))
        return QStringLiteral("codex");
    if (m_selectedModel.startsWith(QLatin1String("antigravity/")))
        return QStringLiteral("antigravity");
    return QStringLiteral("serika");
}

QString IpcClient::permissionMode() const {
    const QString mode = m_settings.value(QStringLiteral("permission")).toString();
    return mode.isEmpty() ? QStringLiteral("standard") : mode;
}

void IpcClient::setPlanMode(bool on) {
    if (m_planMode == on)
        return;
    m_planMode = on;
    emit planModeChanged();
}

void IpcClient::setPilotMode(bool on) {
    if (m_pilotMode == on)
        return;
    // Pilot sends a screenshot with nearly every step, so it spends usage much faster than a
    // normal chat. Say so before the first time (until "Don't show this again").
    if (on && !m_demo && m_ui.value(QStringLiteral("pilotUsageAck")).toBool() == false) {
        emit pilotUsageWarningRequested();
        return;
    }
    m_pilotMode = on;
    emit pilotModeChanged();
}

void IpcClient::setPersona(const QVariantMap &persona) {
    if (m_persona == persona)
        return;
    m_persona = persona;
    emit personaChanged();
}

void IpcClient::confirmPilotMode(bool dontAskAgain) {
    if (dontAskAgain)
        setUi(QStringLiteral("pilotUsageAck"), true);
    if (!m_pilotMode) {
        m_pilotMode = true;
        emit pilotModeChanged();
    }
}

void IpcClient::pilotCall(const QString &method, const QVariantMap &params) {
    request(method, QJsonObject::fromVariantMap(params), QStringLiteral("pilot:") + method);
}

void IpcClient::voiceCall(const QString &method, const QVariantMap &params) {
    request(method, QJsonObject::fromVariantMap(params), QStringLiteral("voice:") + method);
}

void IpcClient::login(const QString &email, const QString &password, const QString &twoFactor) {
    request(QStringLiteral("auth.login"),
            {{QStringLiteral("email"), email}, {QStringLiteral("password"), password}, {QStringLiteral("twoFactor"), twoFactor}},
            QStringLiteral("auth.login"));
}

void IpcClient::registerAccount(const QString &username, const QString &email, const QString &password, const QString &dateOfBirth) {
    request(QStringLiteral("auth.register"),
            {{QStringLiteral("username"), username},
             {QStringLiteral("email"), email},
             {QStringLiteral("password"), password},
             {QStringLiteral("dateOfBirth"), dateOfBirth}},
            QStringLiteral("auth.register"));
}

void IpcClient::requestMagicLink(const QString &email) {
    request(QStringLiteral("auth.magic"), {{QStringLiteral("email"), email}}, QStringLiteral("auth.magic"));
}

void IpcClient::consumeMagicLink(const QString &token, const QString &twoFactor) {
    request(QStringLiteral("auth.magicConsume"),
            {{QStringLiteral("token"), token}, {QStringLiteral("twoFactor"), twoFactor}},
            QStringLiteral("auth.magicConsume"));
}

void IpcClient::logout() {
    if (m_demo) {
        m_signedIn = false;
        m_workspaceReady = false;
        emit accountChanged();
        return;
    }
    m_view->clear();
    m_activeSession.clear();
    emit activeSessionChanged();
    request(QStringLiteral("auth.logout"), {}, QStringLiteral("auth.logout"));
}

void IpcClient::refreshModels(int minAgeMs) {
    if (m_demo || !m_signedIn || m_process.state() != QProcess::Running)
        return;
    const qint64 now = QDateTime::currentMSecsSinceEpoch();
    if (now - m_modelsFetchedAt < minAgeMs)
        return;
    m_modelsFetchedAt = now;
    request(QStringLiteral("models"), {{QStringLiteral("fresh"), true}}, QStringLiteral("models"));
}

void IpcClient::refresh() {
    m_modelsFetchedAt = QDateTime::currentMSecsSinceEpoch();
    if (!m_workspaceReady && m_process.state() == QProcess::Running) {
        m_startupWaiting.insert(QStringLiteral("models"));
        m_startupWaiting.insert(QStringLiteral("sessions"));
        m_startupWaiting.insert(QStringLiteral("projects"));
    }
    request(QStringLiteral("account"), {}, QStringLiteral("account"));
    request(QStringLiteral("models"), {}, QStringLiteral("models"));
    request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
    request(QStringLiteral("projects.list"), {}, QStringLiteral("projects"));
}

void IpcClient::refreshProviders(bool force) {
    m_providersLoading = true;
    emit providersChanged();
    request(QStringLiteral("providers.status"), {{QStringLiteral("refresh"), force}}, QStringLiteral("providers"));
}

void IpcClient::probeClaudeUsage() {
    m_providersLoading = true;
    emit providersChanged();
    request(QStringLiteral("providers.probe"), {}, QStringLiteral("probe"));
}

void IpcClient::checkUpdates() {
    request(QStringLiteral("update.check"), {}, QStringLiteral("update"));
}

void IpcClient::send(const QString &prompt) {
    const QString trimmed = prompt.trimmed();
    if (trimmed.isEmpty() && m_attachments.isEmpty())
        return;
    const QVariantList files = m_attachments;
    if (!m_attachments.isEmpty()) {
        m_attachments.clear();
        emit attachmentsChanged();
    }
    if (m_running || (!m_queue.isEmpty() && m_queuePaused)) {
        m_queue.append(QVariantMap{{QStringLiteral("text"), trimmed}, {QStringLiteral("attachments"), files}});
        emit queueChanged();
        return;
    }
    startSend(trimmed, files);
}

void IpcClient::startSend(const QString &trimmed, const QVariantList &files) {
    // What was typed is now a message; the draft (and a new chat's draft row) goes away.
    if (m_drafts.remove(currentDraftKey()) > 0)
        saveDrafts();
    if (!m_draftKey.isEmpty()) {
        m_draftKey.clear();
    }
    emit draftsChanged();
    Turn user;
    user.role = QStringLiteral("user");
    user.raw = trimmed;
    user.content = trimmed;
    user.attachments = files;
    m_view->append(user);
    setStatus(QString());
    m_stopping = false;
    setRunning(true);
    QJsonObject params{{QStringLiteral("prompt"), trimmed},
                       {QStringLiteral("model"), m_selectedModel},
                       {QStringLiteral("permission"), permissionMode()}};
    if (m_planMode)
        params.insert(QStringLiteral("mode"), QStringLiteral("plan"));
    if (m_pilotMode)
        params.insert(QStringLiteral("computer"), true);
    // The character the agent plays here, or null to drop the chat's.
    params.insert(QStringLiteral("persona"), m_persona.isEmpty() ? QJsonValue() : QJsonValue(QJsonObject::fromVariantMap(m_persona)));
    if (!files.isEmpty()) {
        QJsonArray list;
        for (const QVariant &item : files)
            list.append(QJsonObject::fromVariantMap(item.toMap()));
        params.insert(QStringLiteral("attachments"), list);
    }
    if (!m_activeSession.isEmpty())
        params.insert(QStringLiteral("sessionId"), m_activeSession);
    // This chat runs on its own: it keeps going if you open another chat or project.
    LiveRun run;
    run.runId = QUuid::createUuid().toString(QUuid::WithoutBraces);
    run.sessionId = m_activeSession;
    run.project = m_projectPath;
    run.model = m_view;
    m_runs.insert(run.runId, run);
    m_viewRun = run.runId;
    params.insert(QStringLiteral("runId"), run.runId);
    params.insert(QStringLiteral("project"), m_projectPath);
    request(QStringLiteral("chat.send"), params, QStringLiteral("chat"));
    emit liveChatsChanged();
}

void IpcClient::configureRemote(const QVariantMap &changes) {
    request(QStringLiteral("remote.configure"), QJsonObject::fromVariantMap(changes), QStringLiteral("remote"));
}

void IpcClient::shareSession(const QString &id, bool on) {
    if (id.isEmpty())
        return;
    request(QStringLiteral("remote.share"), {{QStringLiteral("sessionId"), id}, {QStringLiteral("on"), on}}, QStringLiteral("remote"));
    request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
}

void IpcClient::adoptRemoteRun(const QJsonObject &obj) {
    const QString runId = obj.value(QStringLiteral("runId")).toString();
    if (runId.isEmpty() || m_runs.contains(runId))
        return;
    LiveRun run;
    run.runId = runId;
    run.sessionId = obj.value(QStringLiteral("sessionId")).toString();
    run.project = obj.value(QStringLiteral("project")).toString();
    Turn user;
    user.role = QStringLiteral("user");
    user.raw = obj.value(QStringLiteral("prompt")).toString();
    user.content = user.raw;
    // The chat on screen, idle: the reply streams right here, as if it was sent here.
    if (!run.sessionId.isEmpty() && run.sessionId == m_activeSession && m_viewRun.isEmpty() && !m_running) {
        m_view->append(user);
        run.model = m_view;
        m_runs.insert(runId, run);
        m_viewRun = runId;
        m_stopping = false;
        setRunning(true);
    } else {
        // Elsewhere: it runs in the background with the chat so far, ready to open live.
        run.model = new TurnModel(this);
        run.model->replaceAll(obj.value(QStringLiteral("turns")).toArray().toVariantList());
        run.model->append(user);
        Turn reply;
        reply.role = QStringLiteral("assistant");
        reply.streaming = true;
        run.model->append(reply);
        m_runs.insert(runId, run);
    }
    emit liveChatsChanged();
    request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
}

void IpcClient::detachView() {
    if (m_viewRun.isEmpty())
        return;
    auto it = m_runs.find(m_viewRun);
    if (it != m_runs.end()) {
        it->diffs = m_diffs;
        it->agents = m_agents;
        it->approval = m_approval;
        it->rounds = m_roundsSeen;
        it->queue = m_queue;
        it->sessionId = m_activeSession.isEmpty() ? it->sessionId : m_activeSession;
    }
    m_viewRun.clear();
    // The running chat keeps its model; the screen gets a fresh one.
    m_view = new TurnModel(this);
    emit turnsModelChanged();
    m_queue.clear();
    emit queueChanged();
    if (!m_approval.isEmpty()) {
        m_approval.clear();
        emit approvalChanged();
    }
    if (m_running) {
        m_running = false;
        emit runningChanged();
    }
    emit liveChatsChanged();
}

void IpcClient::attachRun(const QString &runId) {
    if (runId == m_viewRun || !m_runs.contains(runId))
        return;
    detachView();
    TurnModel *old = m_view;
    LiveRun &run = m_runs[runId];
    m_view = run.model;
    m_viewRun = runId;
    bool owned = false;
    for (const LiveRun &other : std::as_const(m_runs))
        owned = owned || other.model == old;
    if (!owned && old != m_view)
        old->deleteLater();
    m_activeSession = run.sessionId;
    m_diffs = run.diffs;
    m_agents = run.agents;
    m_approval = run.approval;
    m_roundsSeen = run.rounds;
    m_queue = run.queue;
    m_unread.remove(run.sessionId);
    emit turnsModelChanged();
    emit activeSessionChanged();
    emit diffsChanged();
    emit agentsChanged();
    emit approvalChanged();
    emit queueChanged();
    emit turnsReloaded();
    setRunning(true);
    emit liveChatsChanged();
    // Bring its project and settings along (the turns on screen are already live).
    if (!run.sessionId.isEmpty())
        request(QStringLiteral("sessions.open"), {{QStringLiteral("id"), run.sessionId}}, QStringLiteral("sessionSettings"));
}

void IpcClient::handleBackgroundEvent(LiveRun &run, const QString &event, const QJsonObject &obj) {
    TurnModel *model = run.model;
    if (event == QLatin1String("started")) {
        run.sessionId = obj.value(QStringLiteral("sessionId")).toString();
        run.rounds = 0;
        request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
        emit liveChatsChanged();
    } else if (event == QLatin1String("status")) {
        const QString text = obj.value(QStringLiteral("text")).toString();
        if (text.startsWith(QLatin1String("turn ")) && ++run.rounds > 1)
            nextRound(model, text);
    } else if (event == QLatin1String("chunk") || event == QLatin1String("reasoning")) {
        appendStream(model, event, obj.value(QStringLiteral("text")).toString());
    } else if (event == QLatin1String("reset")) {
        resetRound(model);
    } else if (event == QLatin1String("tool")) {
        updateTool(obj, model);
    } else if (event == QLatin1String("toolOutput")) {
        setToolOutput(model, obj);
    } else if (event == QLatin1String("diff")) {
        mergeDiff(run.diffs, model, obj);
    } else if (event == QLatin1String("subagent")) {
        mergeAgent(run.agents, obj);
    } else if (event == QLatin1String("handoff")) {
        insertHandoff(model, obj);
    } else if (event == QLatin1String("approval")) {
        run.approval = obj.toVariantMap();
        setNotice(QStringLiteral("A chat running in the background is waiting for your approval."));
        emit liveChatsChanged();
    } else {
        // completed, failed or cancelled
        if (!obj.value(QStringLiteral("sessionId")).toString().isEmpty())
            run.sessionId = obj.value(QStringLiteral("sessionId")).toString();
        finishRun(run.runId);
    }
}

void IpcClient::finishRun(const QString &runId) {
    auto it = m_runs.find(runId);
    if (it == m_runs.end())
        return;
    if (!it->sessionId.isEmpty())
        m_unread.insert(it->sessionId);
    if (it->model && it->model != m_view)
        it->model->deleteLater();
    m_runs.erase(it);
    emit liveChatsChanged();
    request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
}

QVariantMap IpcClient::liveChats() const {
    // session id -> "running", "waiting" (for an approval) or "done" (finished while away)
    QVariantMap out = m_demoLive;
    for (const QString &id : m_unread)
        out.insert(id, QStringLiteral("done"));
    for (const LiveRun &run : m_runs) {
        if (run.sessionId.isEmpty())
            continue;
        const bool onScreen = run.runId == m_viewRun;
        const bool waiting = onScreen ? !m_approval.isEmpty() : !run.approval.isEmpty();
        out.insert(run.sessionId, waiting ? QStringLiteral("waiting") : QStringLiteral("running"));
    }
    return out;
}

void IpcClient::stopChat(const QString &sessionId) {
    request(QStringLiteral("chat.cancel"), {{QStringLiteral("sessionId"), sessionId}}, QStringLiteral("cancel"));
}

void IpcClient::gitRefresh() {
    if (m_demo)
        return;
    request(QStringLiteral("git.overview"), {{QStringLiteral("project"), m_projectPath}}, QStringLiteral("git"));
}

void IpcClient::setGit(const QVariantMap &overview) {
    m_git = overview;
    m_git.remove(QStringLiteral("busy"));
    if (!m_gitBusy.isEmpty())
        m_git.insert(QStringLiteral("busy"), m_gitBusy);
    emit gitChanged();
}

void IpcClient::gitAction(const QString &action, int index, const QString &message, const QString &label, const QStringList &paths) {
    // One git operation at a time: a second click while one runs would race it.
    if (!m_gitBusy.isEmpty()) {
        emit gitMessage(QStringLiteral("Wait for \"%1\" to finish.").arg(m_gitBusy.value(QStringLiteral("label")).toString()), true);
        return;
    }
    QJsonObject params{{QStringLiteral("project"), m_projectPath}, {QStringLiteral("action"), action}, {QStringLiteral("message"), message}};
    if (index >= 0)
        params.insert(QStringLiteral("index"), index);
    if (!paths.isEmpty())
        params.insert(QStringLiteral("paths"), QJsonArray::fromStringList(paths));
    m_gitBusy = {{QStringLiteral("action"), action}, {QStringLiteral("index"), index},
                 {QStringLiteral("label"), label.isEmpty() ? action : label},
                 {QStringLiteral("startedAt"), QDateTime::currentMSecsSinceEpoch()}};
    setGit(m_git);
    request(QStringLiteral("git.action"), params, QStringLiteral("gitAction"));
}

void IpcClient::gitBranchesRefresh() {
    request(QStringLiteral("git.branches"), {{QStringLiteral("project"), m_projectPath}}, QStringLiteral("gitBranches"));
}

void IpcClient::gitAccountsRefresh() {
    request(QStringLiteral("git.accounts"), {{QStringLiteral("project"), m_projectPath}}, QStringLiteral("gitAccounts"));
}

void IpcClient::gitAccountSave(const QVariantMap &account) {
    request(QStringLiteral("git.accountSave"), {{QStringLiteral("project"), m_projectPath}, {QStringLiteral("account"), QJsonObject::fromVariantMap(account)}},
            QStringLiteral("gitAccounts"));
}

void IpcClient::gitAccountRemove(const QString &id) {
    request(QStringLiteral("git.accountRemove"), {{QStringLiteral("project"), m_projectPath}, {QStringLiteral("id"), id}}, QStringLiteral("gitAccounts"));
}

void IpcClient::gitAccountUse(const QString &id, bool makeDefault) {
    if (!m_gitBusy.isEmpty()) {
        emit gitMessage(QStringLiteral("Wait for \"%1\" to finish.").arg(m_gitBusy.value(QStringLiteral("label")).toString()), true);
        return;
    }
    m_gitBusy = {{QStringLiteral("action"), QStringLiteral("account")}, {QStringLiteral("index"), -1},
                 {QStringLiteral("label"), QStringLiteral("Switching git account")},
                 {QStringLiteral("startedAt"), QDateTime::currentMSecsSinceEpoch()}};
    setGit(m_git);
    request(QStringLiteral("git.accountUse"), {{QStringLiteral("project"), m_projectPath}, {QStringLiteral("id"), id}, {QStringLiteral("makeDefault"), makeDefault}},
            QStringLiteral("gitAction"));
}

void IpcClient::projectDetails(const QString &project) {
    request(QStringLiteral("project.details"), {{QStringLiteral("project"), project}}, QStringLiteral("projectDetails:") + project);
}

void IpcClient::projectCreateInstructions(const QString &project) {
    request(QStringLiteral("project.createInstructions"), {{QStringLiteral("project"), project}}, QStringLiteral("projectInstructions:") + project);
}

void IpcClient::gitRemoteAuth(const QString &project) {
    request(QStringLiteral("git.remoteAuth"), {{QStringLiteral("project"), project}}, QStringLiteral("gitRemoteAuth:") + project);
}

void IpcClient::gitSetLogin(const QString &project, const QString &login) {
    request(QStringLiteral("git.setLogin"), {{QStringLiteral("project"), project}, {QStringLiteral("login"), login}}, QStringLiteral("gitRemoteAuth:") + project);
}

void IpcClient::gitApplyAccountIn(const QString &project, const QString &id) {
    // Applies the account and makes it the project's default; the answer reloads the sheet.
    request(QStringLiteral("git.accountUse"), {{QStringLiteral("project"), project}, {QStringLiteral("id"), id}, {QStringLiteral("makeDefault"), true}},
            QStringLiteral("gitAccountIn:") + project);
}

void IpcClient::gitAccountDefault(const QString &project, const QString &id) {
    request(QStringLiteral("git.accountDefault"), {{QStringLiteral("project"), project}, {QStringLiteral("id"), id}}, QStringLiteral("gitAccounts"));
}

void IpcClient::gitStashDiff(int index) {
    request(QStringLiteral("git.stashDiff"), {{QStringLiteral("project"), m_projectPath}, {QStringLiteral("index"), index}}, QStringLiteral("gitDiff"));
}

void IpcClient::gitCommitDiff(const QString &hash) {
    request(QStringLiteral("git.commitDiff"), {{QStringLiteral("project"), m_projectPath}, {QStringLiteral("hash"), hash}}, QStringLiteral("gitDiff"));
}

void IpcClient::gitFileDiff(const QString &path, bool untracked) {
    request(QStringLiteral("git.fileDiff"), {{QStringLiteral("project"), m_projectPath}, {QStringLiteral("path"), path}, {QStringLiteral("untracked"), untracked}},
            QStringLiteral("gitDiff"));
}

void IpcClient::gitConflictFile(const QString &path) {
    request(QStringLiteral("git.conflictFile"), {{QStringLiteral("project"), m_projectPath}, {QStringLiteral("path"), path}},
            QStringLiteral("gitConflict"));
}

void IpcClient::addAttachments(const QList<QUrl> &urls) {
    QJsonArray paths;
    for (const QUrl &url : urls) {
        if (url.isLocalFile())
            paths.append(url.toLocalFile());
    }
    if (paths.isEmpty()) {
        setNotice(QStringLiteral("Only files from your computer can be attached."));
        return;
    }
    QJsonArray existing;
    for (const QVariant &item : m_attachments)
        existing.append(QJsonObject::fromVariantMap(item.toMap()));
    request(QStringLiteral("attachments.add"), {{QStringLiteral("paths"), paths}, {QStringLiteral("existing"), existing}}, QStringLiteral("attachments"));
}

/// Ctrl+V: files copied in Explorer, or an image on the clipboard. Returns false for plain text.
bool IpcClient::pasteAttachments() {
    QClipboard *clipboard = QGuiApplication::clipboard();
    const QMimeData *mime = clipboard ? clipboard->mimeData() : nullptr;
    if (!mime)
        return false;
    if (mime->hasUrls()) {
        QList<QUrl> files;
        for (const QUrl &url : mime->urls()) {
            if (url.isLocalFile())
                files.append(url);
        }
        if (!files.isEmpty()) {
            addAttachments(files);
            return true;
        }
    }
    if (mime->hasImage()) {
        const QImage image = qvariant_cast<QImage>(mime->imageData());
        if (!image.isNull()) {
            const QString path = QDir::temp().filePath(QStringLiteral("pasted-%1.png").arg(QDateTime::currentMSecsSinceEpoch()));
            if (image.save(path, "PNG")) {
                addAttachments({QUrl::fromLocalFile(path)});
                return true;
            }
        }
    }
    return false;
}

void IpcClient::removeAttachment(int index) {
    if (index < 0 || index >= m_attachments.size())
        return;
    m_attachments.removeAt(index);
    emit attachmentsChanged();
}

void IpcClient::clearAttachments() {
    if (m_attachments.isEmpty())
        return;
    m_attachments.clear();
    emit attachmentsChanged();
}

void IpcClient::cancel() {
    emit stopRequested();
    if (m_viewRun.isEmpty() && m_activeSession.isEmpty())
        return;
    // Freeze the bubble now. The agent is told to stop; the screen does not wait for it.
    m_stopping = true;
    setRunning(false);
    if (auto it = m_runs.find(m_viewRun); it != m_runs.end())
        it->stopped = true;
    QJsonObject params;
    if (!m_viewRun.isEmpty())
        params.insert(QStringLiteral("runId"), m_viewRun);
    else
        params.insert(QStringLiteral("sessionId"), m_activeSession);
    request(QStringLiteral("chat.cancel"), params, QStringLiteral("cancel"));
}

// The position of a turn among the messages the user wrote: the user turn itself, or the
// prompt an assistant turn answered.
int IpcClient::userIndexFor(int row) const {
    const QList<Turn> &turns = m_view->turns();
    int index = -1;
    for (int i = 0; i <= row && i < turns.size(); ++i) {
        if (turns[i].role == QLatin1String("user"))
            ++index;
    }
    return index;
}

void IpcClient::turnRequest(const QString &method, int row, int offset, const QString &action) {
    if (m_running || m_activeSession.isEmpty()) {
        setNotice(m_running ? QStringLiteral("Wait for the reply to finish, or stop it first.")
                            : QStringLiteral("This chat has not been saved yet."));
        return;
    }
    const int index = userIndexFor(row) + offset;
    if (index < 0)
        return;
    m_turnAction = action;
    const bool session = method != QLatin1String("sessions.rewind");
    request(method, {{QStringLiteral("id"), m_activeSession}, {QStringLiteral("index"), index}},
            session ? QStringLiteral("session") : QStringLiteral("turnAction"));
}

bool IpcClient::canRewindTo(int row) const {
    // Rewinding to an assistant reply keeps it and drops what came after.
    const QList<Turn> &turns = m_view->turns();
    for (int i = row + 1; i < turns.size(); ++i)
        if (turns[i].role == QLatin1String("user"))
            return true;
    return false;
}

void IpcClient::rewindTo(int row) {
    if (!canRewindTo(row))
        return;
    const bool onUser = row < m_view->count() && m_view->turns()[row].role == QLatin1String("user");
    turnRequest(QStringLiteral("sessions.rewind"), row, onUser ? 0 : 1, QStringLiteral("rewind"));
}

void IpcClient::editMessage(int row) { turnRequest(QStringLiteral("sessions.rewind"), row, 0, QStringLiteral("edit")); }
void IpcClient::retryTurn(int row) { turnRequest(QStringLiteral("sessions.rewind"), row, 0, QStringLiteral("retry")); }
void IpcClient::forkFrom(int row) { turnRequest(QStringLiteral("sessions.fork"), row, 0, QString()); }
void IpcClient::deleteTurn(int row) { turnRequest(QStringLiteral("sessions.deleteTurn"), row, 0, QString()); }

void IpcClient::dispatchQueue() {
    if (m_running || m_queue.isEmpty())
        return;
    const QVariantMap next = m_queue.takeFirst().toMap();
    m_queuePaused = false;
    m_queueResumeAt = 0;
    emit queueChanged();
    startSend(next.value(QStringLiteral("text")).toString(), next.value(QStringLiteral("attachments")).toList());
}

void IpcClient::pauseQueue() {
    m_queuePaused = true;
    emit queueChanged();
}

void IpcClient::removeQueued(int index) {
    if (index < 0 || index >= m_queue.size())
        return;
    m_queue.removeAt(index);
    if (m_queue.isEmpty()) {
        m_queuePaused = false;
        m_queueResumeAt = 0;
        m_queueTimer.stop();
    }
    emit queueChanged();
}

void IpcClient::moveQueued(int index, int delta) {
    const int target = index + delta;
    if (index < 0 || index >= m_queue.size() || target < 0 || target >= m_queue.size())
        return;
    m_queue.move(index, target);
    emit queueChanged();
}

void IpcClient::editQueued(int index) {
    if (index < 0 || index >= m_queue.size())
        return;
    const QVariantMap item = m_queue.at(index).toMap();
    m_attachments.append(item.value(QStringLiteral("attachments")).toList());
    emit attachmentsChanged();
    emit composerFill(item.value(QStringLiteral("text")).toString());
    removeQueued(index);
}

void IpcClient::sendQueuedNow(int index) {
    if (index < 0 || index >= m_queue.size())
        return;
    m_queue.move(index, 0);
    emit queueChanged();
    if (m_running) {
        // Stop the current reply; the queue continues once it has stopped.
        m_sendNowPending = true;
        cancel();
    } else {
        dispatchQueue();
    }
}

void IpcClient::resumeQueue() {
    m_queueTimer.stop();
    m_queuePaused = false;
    m_queueResumeAt = 0;
    emit queueChanged();
    dispatchQueue();
}

void IpcClient::resumeQueueAt(qint64 epochSecs) {
    const qint64 wait = epochSecs - QDateTime::currentSecsSinceEpoch();
    if (wait <= 0) {
        resumeQueue();
        return;
    }
    m_queueResumeAt = epochSecs;
    // Timers top out near 24 days; limits reset well within that.
    m_queueTimer.start(int(qMin<qint64>(wait * 1000 + 5000, 0x7fffffff)));
    emit queueChanged();
}

void IpcClient::clearQueue() {
    m_queue.clear();
    m_queuePaused = false;
    m_queueResumeAt = 0;
    m_queueTimer.stop();
    emit queueChanged();
}

void IpcClient::openSession(const QString &id) {
    if (id == m_activeSession && m_view->count() > 0)
        return;
    // You were looking at the chat you are leaving: what it has so far is read.
    markSeen(m_activeSession);
    if (id.startsWith(QLatin1String("draft:"))) {
        if (id == m_draftKey)
            return;
        const QVariantMap draft = m_drafts.value(id).toMap();
        const QString folder = draft.value(QStringLiteral("project")).toString();
        detachView();
        leaveDraft();
        m_activeSession.clear();
        m_view->clear();
        m_diffs.clear();
        m_agents.clear();
        setStatus(QString());
        m_draftKey = id;
        emit activeSessionChanged();
        emit diffsChanged();
        emit agentsChanged();
        emit draftsChanged();
        emit composerFill(draft.value(QStringLiteral("text")).toString());
        if (!folder.isEmpty() && folder != m_projectPath)
            request(QStringLiteral("project.set"), {{QStringLiteral("path"), folder}}, QStringLiteral("settings"));
        return;
    }
    leaveDraft();
    // A chat that is still running opens live, exactly where it is.
    for (const LiveRun &run : std::as_const(m_runs)) {
        if (run.sessionId == id) {
            attachRun(run.runId);
            return;
        }
    }
    if (m_unread.remove(id))
        emit liveChatsChanged();
    request(QStringLiteral("sessions.open"), {{QStringLiteral("id"), id}}, QStringLiteral("session"));
}

QVariantList IpcClient::drafts() const {
    // "fresh" drafts are new chats (their own sidebar row); the others mark unsent text in
    // an existing chat.
    QVariantList out;
    for (auto it = m_drafts.cbegin(); it != m_drafts.cend(); ++it) {
        QVariantMap row = it.value().toMap();
        row.insert(QStringLiteral("id"), it.key());
        row.insert(QStringLiteral("fresh"), it.key().startsWith(QLatin1String("draft:")));
        out.append(row);
    }
    return out;
}

QString IpcClient::draftText() const {
    return m_drafts.value(currentDraftKey()).toMap().value(QStringLiteral("text")).toString();
}

void IpcClient::setDraftText(const QString &text) {
    const QString key = currentDraftKey();
    if (key.isEmpty())
        return;
    QVariantMap draft = m_drafts.value(key).toMap();
    if (draft.value(QStringLiteral("text")).toString() == text && m_drafts.contains(key))
        return;
    const bool newChat = key.startsWith(QLatin1String("draft:"));
    if (text.trimmed().isEmpty() && !newChat) {
        if (m_drafts.remove(key) > 0) {
            emit draftsChanged();
            saveDrafts();
        }
        return;
    }
    const qint64 now = QDateTime::currentSecsSinceEpoch();
    draft.insert(QStringLiteral("text"), text);
    draft.insert(QStringLiteral("updatedAt"), now);
    if (!draft.contains(QStringLiteral("createdAt")))
        draft.insert(QStringLiteral("createdAt"), now);
    if (!draft.contains(QStringLiteral("project")))
        draft.insert(QStringLiteral("project"), m_projectPath);
    m_drafts.insert(key, draft);
    emit draftsChanged();
    saveDrafts();
}

void IpcClient::saveDrafts() {
    // Only drafts with text are worth keeping across restarts.
    if (!m_draftSave.isSingleShot()) {
        m_draftSave.setSingleShot(true);
        m_draftSave.setInterval(600);
        connect(&m_draftSave, &QTimer::timeout, this, [this] {
            QJsonObject keep;
            for (auto it = m_drafts.cbegin(); it != m_drafts.cend(); ++it)
                if (!it.value().toMap().value(QStringLiteral("text")).toString().trimmed().isEmpty())
                    keep.insert(it.key(), QJsonObject::fromVariantMap(it.value().toMap()));
            setUi(QStringLiteral("drafts"), QString::fromUtf8(QJsonDocument(keep).toJson(QJsonDocument::Compact)));
        });
    }
    m_draftSave.start();
}

void IpcClient::leaveDraft() {
    if (m_draftKey.isEmpty())
        return;
    if (m_drafts.value(m_draftKey).toMap().value(QStringLiteral("text")).toString().trimmed().isEmpty()) {
        m_drafts.remove(m_draftKey);
        saveDrafts();
    }
    m_draftKey.clear();
    emit draftsChanged();
}

void IpcClient::newChat() {
    detachView();
    leaveDraft();
    m_activeSession.clear();
    m_folderMissing = false;
    m_folderMissingPath.clear();
    // The new chat shows in the sidebar right away, as a draft, until its first message.
    if (!m_demo) {
        m_draftKey = QStringLiteral("draft:") + QUuid::createUuid().toString(QUuid::WithoutBraces);
        const qint64 now = QDateTime::currentSecsSinceEpoch();
        m_drafts.insert(m_draftKey, QVariantMap{{QStringLiteral("text"), QString()}, {QStringLiteral("project"), m_projectPath},
                                                {QStringLiteral("createdAt"), now}, {QStringLiteral("updatedAt"), now}});
        emit draftsChanged();
        emit composerFill(QString());
    }
    m_view->clear();
    m_diffs.clear();
    m_agents.clear();
    setStatus(QString());
    emit activeSessionChanged();
    emit diffsChanged();
    emit agentsChanged();
}

void IpcClient::newChatIn(const QString &folder) {
    newChat();
    if (!m_draftKey.isEmpty()) {
        QVariantMap draft = m_drafts.value(m_draftKey).toMap();
        draft.insert(QStringLiteral("project"), folder);
        m_drafts.insert(m_draftKey, draft);
        emit draftsChanged();
    }
    if (folder != m_projectPath) {
        request(QStringLiteral("project.set"), {{QStringLiteral("path"), folder}}, QStringLiteral("settings"));
    }
}

void IpcClient::renameSession(const QString &id, const QString &title) {
    if (title.trimmed().isEmpty())
        return;
    request(QStringLiteral("sessions.rename"), {{QStringLiteral("id"), id}, {QStringLiteral("title"), title.trimmed()}}, QStringLiteral("mutated"));
}

// Change one field of a listed session at once, so the sidebar moves before the agent answers.
void IpcClient::patchSession(const QString &id, const QString &key, const QVariant &value) {
    for (QVariant &item : m_sessions) {
        QVariantMap map = item.toMap();
        if (map.value(QStringLiteral("id")).toString() != id)
            continue;
        map.insert(key, value);
        item = map;
        emit sessionsChanged();
        return;
    }
}

void IpcClient::markSeen(const QString &id) {
    if (m_demo || id.isEmpty() || id.startsWith(QLatin1String("draft:")))
        return;
    patchSession(id, QStringLiteral("seenAt"), QDateTime::currentSecsSinceEpoch());
    request(QStringLiteral("sessions.seen"), {{QStringLiteral("id"), id}}, QStringLiteral("background"));
}

void IpcClient::settleSession(const QString &id, bool settled) {
    if (id.isEmpty() || id.startsWith(QLatin1String("draft:")))
        return;
    patchSession(id, QStringLiteral("settledAt"), settled ? QVariant(QDateTime::currentSecsSinceEpoch()) : QVariant());
    if (settled)
        patchSession(id, QStringLiteral("snoozedUntil"), QVariant());
    if (m_demo)
        return;
    request(QStringLiteral("sessions.settle"), {{QStringLiteral("id"), id}, {QStringLiteral("settled"), settled}}, QStringLiteral("background"));
    request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
}

void IpcClient::pinSession(const QString &id, bool pinned) {
    if (id.isEmpty() || id.startsWith(QLatin1String("draft:")))
        return;
    patchSession(id, QStringLiteral("pinnedAt"), pinned ? QVariant(QDateTime::currentSecsSinceEpoch()) : QVariant());
    if (m_demo)
        return;
    request(QStringLiteral("sessions.pin"), {{QStringLiteral("id"), id}, {QStringLiteral("pinned"), pinned}}, QStringLiteral("background"));
    request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
}

void IpcClient::snoozeSession(const QString &id, qint64 untilSecs) {
    if (id.isEmpty() || id.startsWith(QLatin1String("draft:")))
        return;
    patchSession(id, QStringLiteral("snoozedUntil"), untilSecs > 0 ? QVariant(untilSecs) : QVariant());
    if (untilSecs > 0)
        patchSession(id, QStringLiteral("settledAt"), QVariant());
    if (!m_demo) {
        request(QStringLiteral("sessions.snooze"), {{QStringLiteral("id"), id}, {QStringLiteral("until"), untilSecs}}, QStringLiteral("background"));
        request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
    }
    if (untilSecs > 0 && id == m_activeSession)
        settleAndAdvance(QString());   // move on without settling it
}

void IpcClient::settleAndAdvance(const QString &id) {
    const QString leaving = id.isEmpty() ? m_activeSession : id;
    QString project;
    for (const QVariant &item : std::as_const(m_sessions)) {
        const QVariantMap map = item.toMap();
        if (map.value(QStringLiteral("id")).toString() == leaving)
            project = map.value(QStringLiteral("project")).toString();
    }
    if (!id.isEmpty()) {
        settleSession(id, true);
        const bool wasOpen = leaving == m_activeSession;
        offerUndo(QStringLiteral("Settled"), [this, id, wasOpen] {
            settleSession(id, false);
            if (wasOpen)
                openSession(id);
        });
    }
    if (leaving != m_activeSession)
        return;
    // Next thread in the same project that still needs you: newest first, not settled or snoozed.
    const qint64 now = QDateTime::currentSecsSinceEpoch();
    const auto openThread = [&](const QVariantMap &map) {
        return map.value(QStringLiteral("id")).toString() != leaving
               && map.value(QStringLiteral("settledAt")).isNull()
               && map.value(QStringLiteral("snoozedUntil")).toLongLong() <= now;
    };
    for (const QVariant &item : std::as_const(m_sessions)) {
        const QVariantMap map = item.toMap();
        if (openThread(map) && map.value(QStringLiteral("project")).toString() == project) {
            openSession(map.value(QStringLiteral("id")).toString());
            return;
        }
    }
    if (!project.isEmpty())
        newChatIn(project);
    else
        newChat();
}

void IpcClient::offerUndo(const QString &text, std::function<void()> undo, std::function<void()> commit) {
    commitUndo();   // an older offer is settled for good
    m_undoText = text;
    m_undoAction = std::move(undo);
    m_undoCommit = std::move(commit);
    m_undoTimer.start();
    emit undoChanged();
}

void IpcClient::commitUndo() {
    m_undoTimer.stop();
    auto commit = std::move(m_undoCommit);
    m_undoCommit = nullptr;
    m_undoAction = nullptr;
    if (!m_undoText.isEmpty()) {
        m_undoText.clear();
        emit undoChanged();
    }
    if (commit)
        commit();
}

void IpcClient::undo() {
    m_undoTimer.stop();
    auto action = std::move(m_undoAction);
    m_undoAction = nullptr;
    m_undoCommit = nullptr;
    m_undoText.clear();
    emit undoChanged();
    if (action)
        action();
}

void IpcClient::searchChats(const QString &query) {
    m_searchQuery = query.trimmed();
    if (m_searchQuery.size() < 2 || m_demo) {
        if (!m_searchHits.isEmpty()) {
            m_searchHits.clear();
            emit searchChanged();
        }
        return;
    }
    request(QStringLiteral("sessions.search"), {{QStringLiteral("query"), m_searchQuery}}, QStringLiteral("search"));
}

void IpcClient::moveSession(const QString &id, const QString &project) {
    if (id.isEmpty() || project.isEmpty() || id.startsWith(QLatin1String("draft:")))
        return;
    patchSession(id, QStringLiteral("project"), project);
    if (id == m_activeSession) {
        m_projectPath = project;
        emit settingsChanged();
    }
    if (m_demo)
        return;
    request(QStringLiteral("sessions.move"), {{QStringLiteral("id"), id}, {QStringLiteral("project"), project}, {QStringLiteral("active"), id == m_activeSession}},
            QStringLiteral("projects"));
    request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
}

void IpcClient::pinProject(const QString &path, bool pinned) {
    // Shown at once; the agent's list follows.
    const QString key = QDir::cleanPath(QString(path).replace(QLatin1Char('\\'), QLatin1Char('/'))).toLower();
    for (int i = 0; i < m_projects.size(); ++i) {
        QVariantMap row = m_projects[i].toMap();
        if (QDir::cleanPath(row.value(QStringLiteral("path")).toString().replace(QLatin1Char('\\'), QLatin1Char('/'))).toLower() != key)
            continue;
        row.insert(QStringLiteral("pinned"), pinned);
        row.insert(QStringLiteral("pinnedAt"), pinned ? QVariant(QDateTime::currentSecsSinceEpoch()) : QVariant());
        m_projects[i] = row;
        emit projectsChanged();
        break;
    }
    if (m_demo)
        return;
    request(QStringLiteral("projects.pin"), {{QStringLiteral("path"), path}, {QStringLiteral("pinned"), pinned}}, QStringLiteral("projects"));
}

// An empty `paths` forgets the hand-made order (the sidebar sorts folders again).
void IpcClient::reorderProjects(const QStringList &paths, const QStringList &pinned) {
    const auto keyOf = [](const QString &path) {
        return QDir::cleanPath(QString(path).replace(QLatin1Char('\\'), QLatin1Char('/'))).toLower();
    };
    QSet<QString> pinnedKeys;
    for (const QString &path : pinned)
        pinnedKeys.insert(keyOf(path));
    // Rearrange the list we have now, so the folder stays where it was dropped while the agent
    // saves it (no jump back and forth).
    QHash<QString, int> rank;
    for (int i = 0; i < paths.size(); ++i)
        rank.insert(keyOf(paths[i]), i + 1);
    QVariantList placed;
    QVariantList rest;
    for (const QVariant &item : std::as_const(m_projects)) {
        QVariantMap row = item.toMap();
        const QString key = keyOf(row.value(QStringLiteral("path")).toString());
        if (!rank.contains(key)) {
            row.insert(QStringLiteral("order"), QVariant());   // left out: loses its place, like the agent does
            rest.append(row);
            continue;
        }
        row.insert(QStringLiteral("order"), rank.value(key));
        const bool pin = pinnedKeys.contains(key);
        if (pin != row.value(QStringLiteral("pinned")).toBool()) {
            row.insert(QStringLiteral("pinned"), pin);
            row.insert(QStringLiteral("pinnedAt"), pin ? QVariant(QDateTime::currentSecsSinceEpoch()) : QVariant());
        }
        placed.append(row);
    }
    std::stable_sort(placed.begin(), placed.end(), [](const QVariant &a, const QVariant &b) {
        return a.toMap().value(QStringLiteral("order")).toInt() < b.toMap().value(QStringLiteral("order")).toInt();
    });
    m_projects = placed + rest;
    emit projectsChanged();
    if (m_demo)
        return;
    request(QStringLiteral("projects.reorder"), {{QStringLiteral("paths"), QJsonArray::fromStringList(paths)}, {QStringLiteral("pinned"), QJsonArray::fromStringList(pinned)}},
            QStringLiteral("projects"));
}

void IpcClient::renameProject(const QString &path, const QString &name) {
    if (m_demo)
        return;
    request(QStringLiteral("projects.rename"), {{QStringLiteral("path"), path}, {QStringLiteral("name"), name}}, QStringLiteral("projects"));
}

// Deleting a chat hides it at once and waits a few seconds, so Undo can bring it back.
void IpcClient::deleteSession(const QString &id) {
    if (!id.startsWith(QLatin1String("draft:"))) {
        QVariant saved;
        int index = -1;
        for (int i = 0; i < m_sessions.size(); ++i) {
            if (m_sessions[i].toMap().value(QStringLiteral("id")).toString() == id) {
                saved = m_sessions[i];
                index = i;
                break;
            }
        }
        if (index >= 0) {
            for (const LiveRun &run : std::as_const(m_runs))
                if (run.sessionId == id)
                    stopChat(id);
            const bool wasOpen = id == m_activeSession;
            m_sessions.removeAt(index);
            emit sessionsChanged();
            if (wasOpen)
                newChat();
            const QString title = saved.toMap().value(QStringLiteral("title")).toString();
            offerUndo(QStringLiteral("Deleted \u201C%1\u201D").arg(title.left(40)),
                      [this, saved, index, id, wasOpen] {
                          m_sessions.insert(qMin(index, int(m_sessions.size())), saved);
                          emit sessionsChanged();
                          if (wasOpen)
                              openSession(id);
                      },
                      [this, id] { deleteSessionNow(id); });
            return;
        }
    }
    deleteSessionNow(id);
}

void IpcClient::deleteSessionNow(const QString &id) {
    if (id.startsWith(QLatin1String("draft:"))) {
        const bool current = id == m_draftKey;
        m_drafts.remove(id);
        if (current)
            m_draftKey.clear();
        saveDrafts();
        emit draftsChanged();
        if (current)
            newChat();
        return;
    }
    for (const LiveRun &run : std::as_const(m_runs))
        if (run.sessionId == id)
            stopChat(id);
    if (id == m_activeSession)
        newChat();
    if (m_demo)
        return;
    request(QStringLiteral("sessions.delete"), {{QStringLiteral("id"), id}}, QStringLiteral("mutated"));
}

void IpcClient::chooseModel(const QString &id) {
    if (id.isEmpty() || id == m_selectedModel)
        return;
    m_selectedModel = id;
    emit modelsChanged();
    request(QStringLiteral("settings.set"), {{QStringLiteral("key"), QStringLiteral("model")}, {QStringLiteral("value"), id}}, QStringLiteral("settings"));
}

void IpcClient::setLocale(const QString &code) {
    request(QStringLiteral("settings.set"), {{QStringLiteral("key"), QStringLiteral("locale")}, {QStringLiteral("value"), code}}, QStringLiteral("settings"));
}

void IpcClient::setTheme(const QString &name) {
    m_theme = name;
    emit settingsChanged();
    request(QStringLiteral("settings.set"), {{QStringLiteral("key"), QStringLiteral("theme")}, {QStringLiteral("value"), name}}, QStringLiteral("settings"));
}

void IpcClient::setSetting(const QString &key, const QVariant &value) {
    request(QStringLiteral("settings.set"),
            {{QStringLiteral("key"), key}, {QStringLiteral("value"), toStringValue(value)}},
            QStringLiteral("settings"));
}

void IpcClient::setUi(const QString &key, const QVariant &value) {
    m_ui.insert(key, value);
    emit uiChanged();
    request(QStringLiteral("ui.set"), {{QStringLiteral("key"), key}, {QStringLiteral("value"), QJsonValue::fromVariant(value)}}, QStringLiteral("uiSet"));
}

void IpcClient::addProject(const QUrl &folder) {
    const QString path = folder.isLocalFile() ? folder.toLocalFile() : folder.toString();
    if (path.isEmpty())
        return;
    newChat();
    request(QStringLiteral("project.set"), {{QStringLiteral("path"), path}}, QStringLiteral("settings"));
    request(QStringLiteral("projects.list"), {}, QStringLiteral("projects"));
}

void IpcClient::removeProject(const QString &path) {
    request(QStringLiteral("projects.remove"), {{QStringLiteral("path"), path}}, QStringLiteral("projects"));
}

void IpcClient::checkProjects(bool manual) {
    if (manual) {
        m_projectsChecking = true;
        emit projectsChanged();
    }
    request(QStringLiteral("projects.list"), {}, manual ? QStringLiteral("projectsRecheck") : QStringLiteral("projectsCheck"));
}

void IpcClient::relocateProject(const QString &from, const QUrl &to) {
    const QString path = to.isLocalFile() ? to.toLocalFile() : to.toString();
    if (!path.isEmpty())
        request(QStringLiteral("projects.relocate"), {{QStringLiteral("from"), from}, {QStringLiteral("to"), path}}, QStringLiteral("projects"));
}

QUrl IpcClient::nearestFolder(const QString &path) const {
    // A share that is down could hold up the window, so those start from the default place.
    if (path.startsWith(QLatin1String("\\\\")) || path.startsWith(QLatin1String("//")))
        return {};
    QDir dir(path);
    while (!dir.exists()) {
        if (!dir.cdUp())
            return {};
    }
    return QUrl::fromLocalFile(dir.absolutePath());
}

static QString folderKey(const QString &path) {
    return QDir::cleanPath(QString(path).replace(QLatin1Char('\\'), QLatin1Char('/'))).toLower();
}

void IpcClient::applyProjects(const QJsonObject &result, bool manualCheck) {
    const auto missing = [](const QVariantList &list) {
        QVariantMap out; // key -> name
        for (const QVariant &item : list) {
            const QVariantMap row = item.toMap();
            if (!row.value(QStringLiteral("exists")).toBool())
                out.insert(folderKey(row.value(QStringLiteral("path")).toString()), row.value(QStringLiteral("name")));
        }
        return out;
    };
    const QVariantMap before = missing(m_projects);
    m_projects = result.value(QStringLiteral("projects")).toArray().toVariantList();
    const QVariantMap after = missing(m_projects);
    m_projectsChecking = m_projectsChecking && !manualCheck;
    emit projectsChanged();

    // Removing or moving the folder you were in moved you to another one.
    if (result.contains(QStringLiteral("settings"))) {
        applySettings(result.value(QStringLiteral("settings")).toObject());
        request(QStringLiteral("sessions.list"), {}, QStringLiteral("sessions"));
    }

    if (result.contains(QStringLiteral("relocated"))) {
        const QJsonObject moved = result.value(QStringLiteral("relocated")).toObject();
        const QString from = folderKey(moved.value(QStringLiteral("from")).toString());
        const QString to = moved.value(QStringLiteral("to")).toString();
        // Unsent drafts belong to the project too.
        for (auto it = m_drafts.begin(); it != m_drafts.end(); ++it) {
            QVariantMap draft = it.value().toMap();
            if (folderKey(draft.value(QStringLiteral("project")).toString()) == from) {
                draft.insert(QStringLiteral("project"), to);
                it.value() = draft;
            }
        }
        saveDrafts();
        emit draftsChanged();
        const int chats = moved.value(QStringLiteral("chats")).toInt();
        const QString name = QFileInfo(to).fileName();
        setNotice(chats == 1 ? QStringLiteral("Moved 1 chat to %1.").arg(name)
                             : chats > 1 ? QStringLiteral("Moved %1 chats to %2.").arg(chats).arg(name)
                                         : QStringLiteral("Now using %1.").arg(name));
    } else if (manualCheck) {
        QStringList back;
        for (auto it = before.begin(); it != before.end(); ++it) {
            if (!after.contains(it.key()))
                back << it.value().toString();
        }
        if (back.size() == 1)
            setNotice(QStringLiteral("%1 is back.").arg(back.first()));
        else if (!back.isEmpty())
            setNotice(QStringLiteral("%1 folders are back.").arg(back.size()));
        else if (!after.isEmpty())
            setNotice(after.size() == 1 ? QStringLiteral("%1 is still not found.").arg(after.first().toString())
                                        : QStringLiteral("%1 folders are still not found.").arg(after.size()));
    }

    // The folder of the chat on screen is there again, or moved: it can take messages now.
    if (m_folderMissing && !after.contains(folderKey(m_folderMissingPath))) {
        QString path = m_folderMissingPath;
        if (result.contains(QStringLiteral("relocated"))) {
            const QJsonObject moved = result.value(QStringLiteral("relocated")).toObject();
            if (folderKey(moved.value(QStringLiteral("from")).toString()) == folderKey(path))
                path = moved.value(QStringLiteral("to")).toString();
        }
        m_folderMissing = false;
        m_folderMissingPath.clear();
        emit activeSessionChanged();
        request(QStringLiteral("project.set"), {{QStringLiteral("path"), path}}, QStringLiteral("settings"));
    }
}

void IpcClient::resolveApproval(bool allow) {
    const QString id = m_approval.value(QStringLiteral("id")).toString();
    if (id.isEmpty())
        return;
    m_approval.clear();
    emit approvalChanged();
    request(QStringLiteral("approval.resolve"), {{QStringLiteral("id"), id}, {QStringLiteral("allow"), allow}}, QStringLiteral("approval"));
}

bool IpcClient::exportMarkdown(const QUrl &file) {
    QFile out(file.isLocalFile() ? file.toLocalFile() : file.toString());
    if (!out.open(QIODevice::WriteOnly | QIODevice::Text))
        return false;
    QTextStream stream(&out);
    stream.setEncoding(QStringConverter::Utf8);
    stream << "# Serika Code\n\n";
    for (const Turn &turn : m_view->turns()) {
        stream << "## " << (turn.role == QLatin1String("user") ? "You" : "Serika") << "\n\n"
               << turn.content.trimmed() << "\n\n";
    }
    return true;
}

void IpcClient::copyText(const QString &text) {
    if (QClipboard *clipboard = QGuiApplication::clipboard())
        clipboard->setText(text);
}

QString IpcClient::folderName(const QString &path) const {
    const QString name = QFileInfo(path).fileName();
    return name.isEmpty() ? path : name;
}

void IpcClient::browserOpen(const QString &url) {
    m_browserBusy = true;
    m_browserError.clear();
    emit browserChanged();
    browserAction(QStringLiteral("browser.open"), {{QStringLiteral("url"), url}});
}

void IpcClient::browserBack() {
    m_browserBusy = true;
    emit browserChanged();
    browserAction(QStringLiteral("browser.back"), {});
}

void IpcClient::browserForward() {
    m_browserBusy = true;
    emit browserChanged();
    browserAction(QStringLiteral("browser.forward"), {});
}

void IpcClient::browserReload() {
    m_browserBusy = true;
    emit browserChanged();
    browserAction(QStringLiteral("browser.reload"), {});
}

void IpcClient::browserStop() {
    if (m_demo)
        return;
    applyLoad(false, 1.0);
    request(QStringLiteral("browser.stop"), {}, QStringLiteral("browserPoll#%1").arg(m_browserEpoch));
}

void IpcClient::browserClick(double x, double y) {
    request(QStringLiteral("browser.click"), {{QStringLiteral("x"), x}, {QStringLiteral("y"), y}}, QStringLiteral("browser"));
}

void IpcClient::browserWheel(double x, double y, double dy, double dx, int modifiers) {
    if (m_demo)
        return;
    if (!m_browserStreaming) {
        // No live picture: scroll and take a screenshot.
        request(QStringLiteral("browser.wheel"), {{QStringLiteral("x"), x}, {QStringLiteral("y"), y}, {QStringLiteral("dy"), dy}}, QStringLiteral("browser"));
        return;
    }
    // Turns add up and go out at most every 16 ms; the first one at once.
    if (modifiers != m_wheelModifiers)
        flushWheel();
    m_wheelX = x;
    m_wheelY = y;
    m_wheelDx += dx;
    m_wheelDy += dy;
    m_wheelModifiers = modifiers;
    if (!m_wheelTimer.isActive()) {
        flushWheel();
        m_wheelTimer.start();
    }
}

void IpcClient::flushWheel() {
    if (m_wheelDx == 0 && m_wheelDy == 0)
        return;
    request(QStringLiteral("browser.scroll"),
            {{QStringLiteral("x"), m_wheelX}, {QStringLiteral("y"), m_wheelY}, {QStringLiteral("dx"), m_wheelDx},
             {QStringLiteral("dy"), m_wheelDy}, {QStringLiteral("modifiers"), m_wheelModifiers}},
            QStringLiteral("browserMouse"));
    m_wheelDx = 0;
    m_wheelDy = 0;
}

void IpcClient::browserInput(const QString &key, const QString &text) {
    request(QStringLiteral("browser.input"), {{QStringLiteral("key"), key}, {QStringLiteral("text"), text}}, QStringLiteral("browser"));
}

void IpcClient::browserKey(const QString &key, const QString &text, int modifiers) {
    if (m_demo)
        return;
    if (!m_browserStreaming) {
        // No live picture: the old path answers with a screenshot.
        browserInput(key, text);
        return;
    }
    // A key must not overtake the mouse move or wheel turn before it.
    flushMove();
    flushWheel();
    request(QStringLiteral("browser.key"),
            {{QStringLiteral("key"), key}, {QStringLiteral("text"), text}, {QStringLiteral("modifiers"), modifiers}},
            QStringLiteral("browserMouse"));
}

void IpcClient::browserCut() {
    // Copy the selection first; the cut key goes out once the text is on the clipboard.
    m_cutPending = true;
    request(QStringLiteral("browser.copy"), {}, QStringLiteral("browserCopy"));
}

void IpcClient::browserDetect() {
    if (m_demo && qEnvironmentVariable("SERIKA_DEMO_BROWSER") == QLatin1String("missing")) {
        m_browserInstalls = QVariantMap{{QStringLiteral("browsers"), QVariantList{}}, {QStringLiteral("detected"), QVariant::fromValue(nullptr)}};
        emit browserInstallsChanged();
        return;
    }
    if (m_demo) {
        m_browserInstalls = QVariantMap{
            {QStringLiteral("browsers"), QVariantList{
                QVariantMap{{QStringLiteral("name"), QStringLiteral("Microsoft Edge")}, {QStringLiteral("path"), QStringLiteral("C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe")}},
                QVariantMap{{QStringLiteral("name"), QStringLiteral("Google Chrome")}, {QStringLiteral("path"), QStringLiteral("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe")}}}},
            {QStringLiteral("detected"), QStringLiteral("C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe")},
            {QStringLiteral("detectedName"), QStringLiteral("Microsoft Edge")}};
        emit browserInstallsChanged();
        return;
    }
    request(QStringLiteral("browser.detect"), {}, QStringLiteral("browserDetect"));
}

void IpcClient::sendScaleHint() {
    // The densest screen, so a browser the agent starts before the panel is shown is sharp too.
    double scale = 1.0;
    for (const QScreen *screen : QGuiApplication::screens())
        scale = qMax(scale, screen->devicePixelRatio());
    request(QStringLiteral("browser.scaleHint"), {{QStringLiteral("scale"), scale}}, QStringLiteral("browserMouse"));
}

void IpcClient::browserNewTab(const QString &url) {
    m_browserBusy = true;
    m_browserError.clear();
    emit browserChanged();
    browserAction(QStringLiteral("browser.newTab"), {{QStringLiteral("url"), url}});
}

void IpcClient::browserAction(const QString &method, const QJsonObject &params) {
    if (m_demo)
        return;
    // Only the last of several quick switches matters.
    if (method == QLatin1String("browser.switchTab") && !m_browserQueue.isEmpty() &&
        m_browserQueue.last().first == method)
        m_browserQueue.removeLast();
    m_browserQueue.append({method, params});
    ++m_browserEpoch;
    if (!m_browserInFlight)
        browserNext();
}

void IpcClient::browserNext() {
    if (m_browserInFlight || m_browserQueue.isEmpty())
        return;
    const auto next = m_browserQueue.takeFirst();
    m_browserInFlight = true;
    request(next.first, next.second, QStringLiteral("browserAction"));
}

void IpcClient::browserSwitchTab(const QString &id) {
    // Show the switch at once; the browser's answer confirms it.
    QVariantList tabs = m_browser.value(QStringLiteral("tabs")).toList();
    for (QVariant &item : tabs) {
        QVariantMap tab = item.toMap();
        const bool active = tab.value(QStringLiteral("id")).toString() == id;
        tab.insert(QStringLiteral("active"), active);
        if (active) {
            m_browser.insert(QStringLiteral("url"), tab.value(QStringLiteral("url")));
            m_browser.insert(QStringLiteral("title"), tab.value(QStringLiteral("title")));
            m_browser.insert(QStringLiteral("activeTab"), id);
        }
        item = tab;
    }
    m_browser.insert(QStringLiteral("tabs"), tabs);
    emit browserChanged();
    browserAction(QStringLiteral("browser.switchTab"), {{QStringLiteral("id"), id}});
}

void IpcClient::browserCloseTab(const QString &id) {
    QVariantList tabs = m_browser.value(QStringLiteral("tabs")).toList();
    int index = -1;
    bool wasActive = false;
    for (int i = 0; i < tabs.size(); ++i) {
        const QVariantMap tab = tabs[i].toMap();
        if (tab.value(QStringLiteral("id")).toString() == id) {
            index = i;
            wasActive = tab.value(QStringLiteral("active")).toBool();
            break;
        }
    }
    if (index >= 0) {
        tabs.removeAt(index);
        if (tabs.isEmpty()) {
            m_browser.clear();
            m_browserImage.clear();
            emit browserImageChanged();
        } else {
            if (wasActive) {
                QVariantMap next = tabs[qMin(index, int(tabs.size()) - 1)].toMap();
                next.insert(QStringLiteral("active"), true);
                tabs[qMin(index, int(tabs.size()) - 1)] = next;
                m_browser.insert(QStringLiteral("url"), next.value(QStringLiteral("url")));
                m_browser.insert(QStringLiteral("title"), next.value(QStringLiteral("title")));
            }
            m_browser.insert(QStringLiteral("tabs"), tabs);
        }
        emit browserChanged();
    }
    browserAction(QStringLiteral("browser.closeTab"), {{QStringLiteral("id"), id}});
}

void IpcClient::browserResize(int width, int height, double scale) {
    if (m_demo)
        return;
    request(QStringLiteral("browser.resize"),
            {{QStringLiteral("width"), width}, {QStringLiteral("height"), height}, {QStringLiteral("scale"), scale}},
            QStringLiteral("browserPoll#%1").arg(m_browserEpoch));
}

void IpcClient::browserPoll() {
    if (m_demo || m_browserBusy || m_browserInFlight || !m_browserQueue.isEmpty())
        return;
    // While streaming, the picture arrives on its own; the poll only refreshes tabs and address.
    QJsonObject params;
    if (m_browserStreaming)
        params.insert(QStringLiteral("meta"), true);
    request(QStringLiteral("browser.frame"), params, QStringLiteral("browserPoll#%1").arg(m_browserEpoch));
}

void IpcClient::browserStream(bool on) {
    if (m_demo)
        return;
    // Panels come and go (moving between docks), so count who wants the picture.
    m_streamHolders = qMax(0, m_streamHolders + (on ? 1 : -1));
    on = m_streamHolders > 0;
    if (m_browserStreaming == on)
        return;
    m_browserStreaming = on;
    request(QStringLiteral("browser.stream"), {{QStringLiteral("on"), on}}, QStringLiteral("browserStream"));
}

void IpcClient::browserMouse(const QString &type, double x, double y, const QString &button, int buttons, int clicks, int modifiers) {
    if (m_demo)
        return;
    const QJsonObject params{{QStringLiteral("type"), type}, {QStringLiteral("x"), x}, {QStringLiteral("y"), y},
                             {QStringLiteral("button"), button}, {QStringLiteral("buttons"), buttons},
                             {QStringLiteral("clicks"), clicks}, {QStringLiteral("modifiers"), modifiers}};
    if (type == QLatin1String("move")) {
        // Only the latest position matters; the first move of a burst goes at once.
        m_pendingMove = params;
        if (!m_moveTimer.isActive()) {
            flushMove();
            m_moveTimer.start();
        }
        return;
    }
    // A press lands where the pointer is now: send the waiting move first.
    flushMove();
    flushWheel();
    request(QStringLiteral("browser.mouse"), params, QStringLiteral("browserMouse"));
}

void IpcClient::flushMove() {
    if (m_pendingMove.isEmpty())
        return;
    request(QStringLiteral("browser.mouse"), std::exchange(m_pendingMove, QJsonObject()), QStringLiteral("browserMouse"));
}

void IpcClient::browserCopy() {
    m_cutPending = false;
    request(QStringLiteral("browser.copy"), {}, QStringLiteral("browserCopy"));
}
void IpcClient::browserSelectAll() { request(QStringLiteral("browser.selectAll"), {}, QStringLiteral("browserMouse")); }

void IpcClient::browserPaste() {
    const QClipboard *clipboard = QGuiApplication::clipboard();
    const QString text = clipboard ? clipboard->text() : QString();
    if (!text.isEmpty())
        browserKey(QString(), text, 0);   // in order with the keys typed around it
}

void IpcClient::updateTerminal(const QString &id, const QVariantMap &changes) {
    for (QVariant &row : m_terminals) {
        QVariantMap map = row.toMap();
        if (map.value(QStringLiteral("id")).toString() != id)
            continue;
        for (auto it = changes.begin(); it != changes.end(); ++it)
            map.insert(it.key(), it.value());
        row = map;
        emit terminalsChanged();
        return;
    }
}

void IpcClient::terminalOpen(const QString &cwd) {
    if (m_demo) {
        const QString id = QStringLiteral("demo%1").arg(m_terminals.size() + 1);
        m_terminals.append(QVariantMap{{QStringLiteral("id"), id}, {QStringLiteral("shell"), QStringLiteral("pwsh")},
                                       {QStringLiteral("cwd"), m_projectPath}, {QStringLiteral("running"), false}, {QStringLiteral("exited"), false}});
        m_termText[id] = QStringLiteral("PS> cargo test --workspace\n   Compiling serika-runtime v0.2.0\n    Finished test [unoptimized] target(s) in 4.31s\ntest result: ok. 76 passed; 0 failed\n");
        emit terminalsChanged();
        return;
    }
    QJsonObject params;
    if (!cwd.isEmpty())
        params.insert(QStringLiteral("cwd"), cwd);
    request(QStringLiteral("terminal.open"), params, QStringLiteral("terminalOpen"));
}

void IpcClient::terminalRun(const QString &id, const QString &command) {
    const QString shown = QStringLiteral("❯ ") + command + QLatin1Char('\n');
    m_termText[id].append(shown);
    emit terminalOutput(id, shown, false);
    updateTerminal(id, {{QStringLiteral("running"), true}});
    request(QStringLiteral("terminal.run"), {{QStringLiteral("id"), id}, {QStringLiteral("command"), command}}, QStringLiteral("terminal"));
}

void IpcClient::terminalInterrupt(const QString &id) {
    request(QStringLiteral("terminal.interrupt"), {{QStringLiteral("id"), id}}, QStringLiteral("terminal"));
}

void IpcClient::terminalClose(const QString &id) {
    for (int i = 0; i < m_terminals.size(); ++i) {
        if (m_terminals[i].toMap().value(QStringLiteral("id")).toString() == id) {
            m_terminals.removeAt(i);
            break;
        }
    }
    m_termText.remove(id);
    emit terminalsChanged();
    request(QStringLiteral("terminal.close"), {{QStringLiteral("id"), id}}, QStringLiteral("terminal"));
}

QString IpcClient::terminalText(const QString &id) const { return m_termText.value(id); }

void IpcClient::terminalClear(const QString &id) {
    m_termText[id].clear();
    emit terminalsChanged();
}

void IpcClient::mcpRefresh() { request(QStringLiteral("mcp.list"), {}, QStringLiteral("mcp")); }
void IpcClient::mcpConnect(const QString &name) { request(QStringLiteral("mcp.connect"), {{QStringLiteral("name"), name}}, QStringLiteral("mcp")); }
void IpcClient::mcpToggle(const QString &name, bool enabled) {
    request(QStringLiteral("mcp.toggle"), {{QStringLiteral("name"), name}, {QStringLiteral("enabled"), enabled}}, QStringLiteral("mcp"));
}
void IpcClient::mcpSave(const QString &name, const QString &definition) {
    request(QStringLiteral("mcp.save"), {{QStringLiteral("name"), name}, {QStringLiteral("definition"), definition}}, QStringLiteral("mcp"));
}
void IpcClient::mcpRemove(const QString &name) { request(QStringLiteral("mcp.remove"), {{QStringLiteral("name"), name}}, QStringLiteral("mcp")); }
void IpcClient::connectorAdd(const QString &id, const QString &token) {
    QJsonObject params{{QStringLiteral("id"), id}};
    if (!token.isEmpty())
        params.insert(QStringLiteral("token"), token);
    request(QStringLiteral("connectors.add"), params, QStringLiteral("connectors"));
}
void IpcClient::connectorAddClient(const QString &id, const QString &clientId, const QString &clientSecret) {
    QJsonObject params{{QStringLiteral("id"), id}, {QStringLiteral("clientId"), clientId}};
    if (!clientSecret.isEmpty())
        params.insert(QStringLiteral("clientSecret"), clientSecret);
    request(QStringLiteral("connectors.add"), params, QStringLiteral("connectors"));
}
void IpcClient::connectorAddCustom(const QVariantMap &spec) {
    request(QStringLiteral("connectors.addCustom"), QJsonObject::fromVariantMap(spec), QStringLiteral("connectors"));
}
void IpcClient::connectorSignIn(const QString &name) {
    request(QStringLiteral("connectors.signIn"), {{QStringLiteral("name"), name}}, QStringLiteral("connectors"));
}
void IpcClient::connectorSignOut(const QString &name) {
    request(QStringLiteral("connectors.signOut"), {{QStringLiteral("name"), name}}, QStringLiteral("connectors"));
}
void IpcClient::connectorSetToken(const QString &name, const QString &value) {
    request(QStringLiteral("connectors.setToken"), {{QStringLiteral("name"), name}, {QStringLiteral("value"), value}}, QStringLiteral("connectors"));
}
void IpcClient::connectorToggleTool(const QString &name, const QString &tool, bool enabled) {
    request(QStringLiteral("connectors.toggleTool"),
            {{QStringLiteral("name"), name}, {QStringLiteral("tool"), tool}, {QStringLiteral("enabled"), enabled}}, QStringLiteral("connectors"));
}
void IpcClient::connectorImportScan() { request(QStringLiteral("connectors.importScan"), {}, QStringLiteral("connectorImports")); }
void IpcClient::connectorImport(const QStringList &keys) {
    request(QStringLiteral("connectors.import"), {{QStringLiteral("keys"), QJsonArray::fromStringList(keys)}}, QStringLiteral("connectors"));
}

// Connectors for screenshots: one signed in, one waiting for a sign-in, a token one, a local one.
QVariantList IpcClient::demoConnectors() const {
    auto tool = [](const char *name, const char *description, const char *risk, bool enabled = true) {
        return QVariantMap{{QStringLiteral("name"), QString::fromLatin1(name)}, {QStringLiteral("description"), QString::fromLatin1(description)},
                           {QStringLiteral("risk"), QString::fromLatin1(risk)}, {QStringLiteral("enabled"), enabled}};
    };
    auto server = [](const char *name, const char *connector, const char *title, const char *color, const char *state, const char *auth,
                     const char *transport, const char *target, const QVariantList &tools) {
        return QVariantMap{{QStringLiteral("name"), QString::fromLatin1(name)}, {QStringLiteral("connector"), QString::fromLatin1(connector)},
                           {QStringLiteral("title"), QString::fromLatin1(title)}, {QStringLiteral("color"), QString::fromLatin1(color)},
                           {QStringLiteral("source"), QStringLiteral("Serika")}, {QStringLiteral("enabled"), true}, {QStringLiteral("editable"), true},
                           {QStringLiteral("state"), QString::fromLatin1(state)}, {QStringLiteral("auth"), QString::fromLatin1(auth)},
                           {QStringLiteral("transport"), QString::fromLatin1(transport)}, {QStringLiteral("target"), QString::fromLatin1(target)},
                           {QStringLiteral("protocol"), QStringLiteral("2025-06-18")}, {QStringLiteral("era"), QStringLiteral("legacy")},
                           {QStringLiteral("signedInTo"), QString::fromLatin1(std::strcmp(auth, "oauth") == 0 ? "https://mcp.linear.app" : "")},
                           {QStringLiteral("tools"), tools}};
    };
    QVariantMap notion = server("notion", "notion", "Notion", "#191919", "auth", "needed", "http", "https://mcp.notion.com/mcp", {});
    notion.insert(QStringLiteral("error"), QStringLiteral("notion needs you to sign in."));
    QVariantMap files = server("files", "", "files", "", "ready", "none", "stdio", "npx -y @modelcontextprotocol/server-filesystem .",
                               {tool("read_text_file", "Read a file", "read"), tool("write_file", "Write a file", "write")});
    files.insert(QStringLiteral("connector"), QVariant());
    files.insert(QStringLiteral("title"), QStringLiteral("files"));
    return {
        server("linear", "linear", "Linear", "#5e6ad2", "ready", "oauth", "http", "https://mcp.linear.app/mcp",
               {tool("list_issues", "List issues", "read"), tool("get_issue", "Get an issue", "read"), tool("create_issue", "Create an issue", "write"),
                tool("create_comment", "Comment on an issue", "write"), tool("delete_comment", "Delete a comment", "destructive", false)}),
        server("github", "github", "GitHub", "#24292f", "ready", "token", "http", "https://api.githubcopilot.com/mcp/",
               {tool("search_code", "Search code", "read"), tool("get_pull_request", "Read a pull request", "read"), tool("create_pull_request", "Open a pull request", "write")}),
        notion,
        files,
    };
}

void IpcClient::skillsRefresh() { request(QStringLiteral("skills.list"), {}, QStringLiteral("skills")); }
void IpcClient::skillsToggle(const QString &name, bool enabled) {
    request(QStringLiteral("skills.toggle"), {{QStringLiteral("name"), name}, {QStringLiteral("enabled"), enabled}}, QStringLiteral("skills"));
}
void IpcClient::deleteProject(const QString &path) {
    request(QStringLiteral("projects.delete"), {{QStringLiteral("path"), path}}, QStringLiteral("projects"));
}

void IpcClient::browserClose() {
    m_browser.clear();
    emit browserChanged();
    applyLoad(false, 0);
    request(QStringLiteral("browser.close"), {}, QStringLiteral("browserClosed"));
}

void IpcClient::loadDemo() {
    // SERIKA_DEMO_UI='{"dockSide":"bottom"}' sets interface preferences for screenshots.
    const QJsonDocument demoUi = QJsonDocument::fromJson(qgetenv("SERIKA_DEMO_UI"));
    if (demoUi.isObject()) {
        m_ui = demoUi.object().toVariantMap();
        emit uiChanged();
    }
    // Two sub-agents: one still working, one finished.
    {
        const qint64 nowMs = QDateTime::currentMSecsSinceEpoch();
        m_agents = {
            QVariantMap{{QStringLiteral("id"), QStringLiteral("a1")}, {QStringLiteral("name"), QStringLiteral("Audit provider timeouts")},
                        {QStringLiteral("task"), QStringLiteral("Check every fetch_* function in providers.rs for a missing timeout and list them with line numbers.")},
                        {QStringLiteral("model"), QStringLiteral("claude-code/sonnet")}, {QStringLiteral("status"), QStringLiteral("running")},
                        {QStringLiteral("activity"), QStringLiteral("search_text fetch_.*timeout")}, {QStringLiteral("tools"), 4},
                        {QStringLiteral("startedAt"), nowMs - 41000}},
            QVariantMap{{QStringLiteral("id"), QStringLiteral("a2")}, {QStringLiteral("name"), QStringLiteral("Find duplicate model ids")},
                        {QStringLiteral("task"), QStringLiteral("Look for model ids that two providers both report and say how the picker shows them.")},
                        {QStringLiteral("model"), QStringLiteral("z-ai/glm-5.3-flash")}, {QStringLiteral("status"), QStringLiteral("done")},
                        {QStringLiteral("activity"), QStringLiteral("Finished")}, {QStringLiteral("tools"), 7},
                        {QStringLiteral("summary"), QStringLiteral("Two ids collide: `openai/gpt-4o` (OpenAI API and Serika) and `anthropic/claude-haiku-5.5`. The picker shows both rows with the same name; prefixing the provider fixes it.")},
                        {QStringLiteral("startedAt"), nowMs - 95000}, {QStringLiteral("endedAt"), nowMs - 62000}}};
    }
    // SERIKA_DEMO_QUEUE=1 shows two queued messages, paused by a limit.
    if (qEnvironmentVariableIntValue("SERIKA_DEMO_QUEUE") == 1) {
        m_queue = {QVariantMap{{QStringLiteral("text"), QStringLiteral("Now add tests for the model cache")}, {QStringLiteral("attachments"), QVariantList{}}},
                   QVariantMap{{QStringLiteral("text"), QStringLiteral("Then update the README with the new provider setup steps")}, {QStringLiteral("attachments"), QVariantList{}}}};
        m_queuePaused = true;
    }
    // SERIKA_DEMO_MODEL picks the selected model, e.g. claude-code/opus.
    if (qEnvironmentVariableIsSet("SERIKA_DEMO_MODEL"))
        m_selectedModel = qEnvironmentVariable("SERIKA_DEMO_MODEL");
    m_signedIn = true;
    m_accountLoaded = true;
    m_username = QStringLiteral("alex");
    m_email = QStringLiteral("alex@example.com");
    m_plan = QStringLiteral("Serika+ AI Max");
    m_isPremium = true;
    m_periodEnd = QStringLiteral("2026-11-30T00:00:00Z");
    m_avatarUrl = qEnvironmentVariable("SERIKA_DEMO_AVATAR");
    m_sessionPercent = 0.16;
    m_weeklyPercent = 0.36;
    m_sessionUsed = 72022;
    m_sessionLimit = 45000000;
    m_weeklyUsed = 872549;
    m_weeklyLimit = 240000000;
    m_sessionResetsAt = QDateTime::currentDateTimeUtc().addSecs(4 * 3600 + 57 * 60).toString(Qt::ISODate);
    m_weeklyResetsAt = QDateTime::currentDateTimeUtc().addDays(3).toString(Qt::ISODate);
    emit accountChanged();

    const auto model = [](const char *id, const char *name, bool premium, double mult, const char *provider) {
        return QVariantMap{{QStringLiteral("id"), s(id)},
                           {QStringLiteral("name"), s(name)},
                           {QStringLiteral("premium"), premium},
                           {QStringLiteral("usageMultiplier"), mult},
                           {QStringLiteral("provider"), s(provider)}};
    };
    m_freeModels = {model("openrouter/free", "openrouter Free", false, 1, "openrouter"),
                    model("deepseek/deepseek-v4.1-flash", "DeepSeek V4.1 Flash", false, 1, "deepseek"),
                    model("anthropic/claude-haiku-5.5", "Claude Haiku 5.5", false, 1, "anthropic")};
    m_premiumModels = {model("anthropic/claude-3.5-sonnet", "Claude 3.5 Sonnet", true, 5, "anthropic"),
                       model("openai/gpt-4o", "GPT-4o", true, 5, "openai"),
                       model("google/gemini-2.5-pro", "Gemini 2.5 Pro", true, 11, "google"),
                       model("google/gemini-3-flash", "Gemini 3 Flash", true, 1.5, "google")};
    const qint64 now = QDateTime::currentSecsSinceEpoch();
    const auto agentModel = [](const char *id, const char *name, const char *description, bool effort) {
        QVariantList efforts;
        if (effort)
            efforts = {s("low"), s("medium"), s("high"), s("xhigh"), s("max")};
        return QVariantMap{{QStringLiteral("id"), s(id)}, {QStringLiteral("name"), s(name)}, {QStringLiteral("description"), s(description)},
                           {QStringLiteral("provider"), s("claude-code")}, {QStringLiteral("efforts"), efforts}};
    };
    // SERIKA_DEMO_LIMIT=1 shows Claude Code with its weekly limit reached.
    const bool demoLimit = qEnvironmentVariableIntValue("SERIKA_DEMO_LIMIT") == 1;
    QVariantMap claudeUsage{
        {QStringLiteral("updated_at"), now},
        {QStringLiteral("limited"), demoLimit},
        {QStringLiteral("windows"),
         QVariantList{QVariantMap{{QStringLiteral("key"), s("five_hour")}, {QStringLiteral("label"), s("5-hour session")}, {QStringLiteral("used"), 0.18}, {QStringLiteral("resets_at"), now + 3 * 3600}, {QStringLiteral("status"), s("allowed")}},
                      QVariantMap{{QStringLiteral("key"), s("seven_day")}, {QStringLiteral("label"), s("Weekly")}, {QStringLiteral("used"), demoLimit ? 1.0 : 0.62}, {QStringLiteral("resets_at"), now + 3 * 86400}, {QStringLiteral("status"), s(demoLimit ? "rejected" : "allowed")}}}}};
    m_providers = {
        QVariantMap{{QStringLiteral("id"), s("claude")}, {QStringLiteral("name"), s("Claude Code")}, {QStringLiteral("installed"), true},
                    {QStringLiteral("version"), s("2.1.314 (Claude Code)")}, {QStringLiteral("signed_in"), true}, {QStringLiteral("account"), s("you@example.com")},
                    {QStringLiteral("plan"), s("Max")}, {QStringLiteral("detail"), s("Signed in with your Claude subscription.")},
                    {QStringLiteral("binary"), s("C:\\Users\\you\\.local\\bin\\claude.exe")}, {QStringLiteral("install_hint"), s("npm install -g @anthropic-ai/claude-code")},
                    {QStringLiteral("login_hint"), s("claude auth login")}, {QStringLiteral("docs_url"), s("https://claude.com/product/claude-code")},
                    {QStringLiteral("usage_url"), s("https://claude.ai/settings/usage")}, {QStringLiteral("usage"), claudeUsage},
                    {QStringLiteral("models_live"), true},
                    {QStringLiteral("models"), QVariantList{agentModel("claude-code/default", "Default (recommended)", "Opus 5.5 · Best for everyday, complex tasks", true),
                                                            agentModel("claude-code/opus", "Opus 5.5", "Best for everyday, complex tasks", true),
                                                            agentModel("claude-code/fable", "Fable 5.1", "Most capable for your hardest and longest-running tasks", true),
                                                            agentModel("claude-code/sonnet", "Sonnet 5.5", "Efficient for routine tasks", true),
                                                            agentModel("claude-code/haiku", "Haiku 5.5", "Fastest for quick answers", true),
                                                            agentModel("claude-code/claude-haiku-4-5-20251001", "Haiku 4.5", "Fastest for quick answers", false)}}},
        QVariantMap{{QStringLiteral("id"), s("codex")}, {QStringLiteral("name"), s("Codex")}, {QStringLiteral("installed"), false},
                    {QStringLiteral("detail"), s("Codex is not installed.")}, {QStringLiteral("install_hint"), s("npm install -g @openai/codex")},
                    {QStringLiteral("login_hint"), s("codex login")}, {QStringLiteral("docs_url"), s("https://developers.openai.com/codex/cli")},
                    {QStringLiteral("usage_url"), s("https://chatgpt.com/codex/settings/usage")},
                    {QStringLiteral("models"), QVariantList{model("codex/default", "Codex", false, 1, "codex")}}},
        QVariantMap{{QStringLiteral("id"), s("antigravity")}, {QStringLiteral("name"), s("Antigravity")}, {QStringLiteral("installed"), true},
                    {QStringLiteral("version"), s("1.6.1")}, {QStringLiteral("signed_in"), true}, {QStringLiteral("plan"), s("Google AI Pro")},
                    {QStringLiteral("detail"), s("Signed in with Google.")}, {QStringLiteral("binary"), s("C:\\Users\\you\\AppData\\Local\\agy\\bin\\agy.exe")},
                    {QStringLiteral("install_hint"), s("irm https://antigravity.google/cli/install.ps1 | iex")}, {QStringLiteral("login_hint"), s("agy")},
                    {QStringLiteral("docs_url"), s("https://antigravity.google")}, {QStringLiteral("usage_url"), s("https://antigravity.google")},
                    {QStringLiteral("usage"), QVariantMap{{QStringLiteral("updated_at"), now}, {QStringLiteral("limited"), false},
                        {QStringLiteral("windows"), QVariantList{
                            QVariantMap{{QStringLiteral("key"), s("gemini-5h")}, {QStringLiteral("label"), s("Gemini · 5-hour")}, {QStringLiteral("used"), 0.11}, {QStringLiteral("resets_at"), now + 4 * 3600}, {QStringLiteral("status"), s("allowed")}},
                            QVariantMap{{QStringLiteral("key"), s("gemini-weekly")}, {QStringLiteral("label"), s("Gemini · Weekly")}, {QStringLiteral("used"), 0.24}, {QStringLiteral("resets_at"), now + 6 * 86400}, {QStringLiteral("status"), s("allowed")}},
                            QVariantMap{{QStringLiteral("key"), s("3p-5h")}, {QStringLiteral("label"), s("Claude and GPT · 5-hour")}, {QStringLiteral("used"), 0.0}, {QStringLiteral("status"), s("allowed")}}}}}},
                    {QStringLiteral("models_live"), true},
                    {QStringLiteral("models"), QVariantList{model("antigravity/default", "Default", false, 1, "antigravity"), model("antigravity/gemini-4-neon", "Gemini Neon", false, 1, "antigravity"),
                                                            model("antigravity/gemini-4-carbon", "Gemini Carbon", false, 1, "antigravity"), model("antigravity/claude-opus-5-5", "Claude Opus 5.5", false, 1, "antigravity")}}}};
    emit modelsChanged();
    emit providersChanged();

    const auto session = [now](const char *id, const char *title, qint64 ago, const char *project) {
        return QVariantMap{{QStringLiteral("id"), s(id)}, {QStringLiteral("title"), s(title)}, {QStringLiteral("updatedAt"), now - ago}, {QStringLiteral("project"), s(project)}};
    };
    const QString here = QDir::currentPath();
    m_sessions = {session("a", "Wire live /models discovery", 3600 * 2, "C:/Code/acme-api"),
                  session("b", "Add rate limiting to uploads", 3600 * 20, "C:/Code/acme-api"),
                  session("c", "Why is the checkout test flaky?", 86400 * 3, "C:/Code/storefront"),
                  session("d", "Build Pomodoro timer in React", 86400 * 12, "C:/Code/pomodoro"),
                  session("e", "OAuth 2.0 flow diagram", 86400 * 40, "C:/Code/storefront"),
                  session("f", "Bump axios and fix types", 86400 * 2, "C:/Code/acme-api"),
                  session("g", "Draft release notes", 3600 * 5, "C:/Code/acme-api")};
    // Show every thread state: pinned, unread, settled and snoozed.
    const auto patch = [this](int index, const char *key, const QVariant &value) {
        QVariantMap map = m_sessions[index].toMap();
        map.insert(QString::fromLatin1(key), value);
        m_sessions[index] = map;
    };
    patch(0, "pinnedAt", now - 600);
    patch(0, "seenAt", now);
    patch(1, "seenAt", now - 86400);         // a reply came in since: unread
    patch(2, "seenAt", now);
    patch(3, "settledAt", now - 86400 * 11);
    patch(4, "settledAt", now - 86400 * 30);
    patch(5, "settledAt", now - 3600);
    patch(6, "snoozedUntil", now + 3600 * 16);
    emit sessionsChanged();
    m_projects = {QVariantMap{{QStringLiteral("path"), s("C:/Code/acme-api")}, {QStringLiteral("name"), s("acme-api")}, {QStringLiteral("lastUsed"), now - 1800}, {QStringLiteral("exists"), true}, {QStringLiteral("sessionCount"), 2}, {QStringLiteral("current"), true}},
                  QVariantMap{{QStringLiteral("path"), s("C:/Code/storefront")}, {QStringLiteral("name"), s("storefront")}, {QStringLiteral("lastUsed"), now - 86400 * 3}, {QStringLiteral("exists"), true}, {QStringLiteral("sessionCount"), 2}, {QStringLiteral("current"), false}},
                  QVariantMap{{QStringLiteral("path"), s("C:/Code/pomodoro")}, {QStringLiteral("name"), s("pomodoro")}, {QStringLiteral("lastUsed"), now - 86400 * 12}, {QStringLiteral("exists"), true}, {QStringLiteral("sessionCount"), 1}, {QStringLiteral("current"), false}},
                  QVariantMap{{QStringLiteral("path"), s("C:/Code/old-prototype")}, {QStringLiteral("name"), s("old-prototype")}, {QStringLiteral("lastUsed"), now - 86400 * 60}, {QStringLiteral("exists"), false}, {QStringLiteral("sessionCount"), 0}, {QStringLiteral("current"), false}}};
    // SERIKA_DEMO_SIDEBAR=1: a fuller sidebar (a pinned folder, more folders and chats, chats
    // running and waiting) for screenshots of it.
    if (qEnvironmentVariableIntValue("SERIKA_DEMO_SIDEBAR") == 1) {
        const auto add = [&](const char *id, const char *title, qint64 ago, const char *project) {
            m_sessions.append(session(id, title, ago, project));
        };
        add("h", "Paginate the orders endpoint", 3600 * 26, "C:/Code/acme-api");
        add("i", "Retry webhooks with backoff", 86400 * 4, "C:/Code/acme-api");
        add("j", "Explain the auth middleware", 86400 * 6, "C:/Code/acme-api");
        add("k", "Write the migration for invoices table and backfill the totals column safely", 86400 * 8, "C:/Code/acme-api");
        add("l", "Dark mode for the product page", 900, "C:/Code/storefront");
        add("m", "Fix the broken image carousel on Safari", 3600 * 3, "C:/Code/storefront");
        add("n", "Terraform: split the staging state", 3600 * 7, "C:/Code/infra");
        add("o", "Upgrade Docusaurus to v4", 86400 * 2, "C:/Code/docs-site");
        for (int i = m_sessions.size() - 8; i < m_sessions.size(); ++i) {
            QVariantMap map = m_sessions[i].toMap();
            map.insert(QStringLiteral("seenAt"), now);
            m_sessions[i] = map;
        }
        patch(m_sessions.size() - 7, "seenAt", now - 86400 * 9);   // unread
        m_demoLive.insert(QStringLiteral("l"), QStringLiteral("running"));
        m_demoLive.insert(QStringLiteral("n"), QStringLiteral("waiting"));
        const auto folder = [now](const char *path, const char *name, qint64 ago, bool pinned) {
            return QVariantMap{{QStringLiteral("path"), s(path)}, {QStringLiteral("name"), s(name)}, {QStringLiteral("lastUsed"), now - ago},
                               {QStringLiteral("exists"), true}, {QStringLiteral("current"), false}, {QStringLiteral("pinned"), pinned},
                               {QStringLiteral("pinnedAt"), pinned ? QVariant(now - 86400) : QVariant()}};
        };
        QVariantMap storefront = m_projects[1].toMap();
        storefront.insert(QStringLiteral("pinned"), true);
        storefront.insert(QStringLiteral("pinnedAt"), now - 86400 * 2);
        m_projects = {storefront, m_projects[0], folder("C:/Code/infra", "infra", 3600 * 7, false),
                      folder("C:/Code/docs-site", "docs-site", 86400 * 2, false), m_projects[2], m_projects[3]};
        emit sessionsChanged();
        emit liveChatsChanged();
    }
    emit projectsChanged();
    m_projectName = QStringLiteral("acme-api");
    m_projectPath = s("C:/Code/acme-api");
    emit settingsChanged();
    m_startupWaiting.clear();
    m_workspaceReady = true;
    updateStartup();
    Q_UNUSED(here)

    QVariantList turns;
    turns.append(QVariantMap{{QStringLiteral("role"), QStringLiteral("user")},
                             {QStringLiteral("content"), QStringLiteral("wire live /models discovery and check every provider call has a timeout")}});
    turns.append(QVariantMap{
        {QStringLiteral("role"), QStringLiteral("assistant")},
        {QStringLiteral("reasoning"),
         QStringLiteral("1. Searching the workspace for model discovery and provider calls.\n"
                        "2. Inspected providers.rs and client.rs.\n"
                        "3. Verified the chat client streams reasoning and tool calls separately.\n"
                        "4. Ran the workspace tests to confirm everything passes.")},
        {QStringLiteral("tools"),
         QVariantList{QVariantMap{{QStringLiteral("name"), QStringLiteral("search_text")}, {QStringLiteral("state"), QStringLiteral("ok")}, {QStringLiteral("summary"), QStringLiteral("timeout")}, {QStringLiteral("result"), QStringLiteral("14 matches in 5 files")}, {QStringLiteral("output"), QStringLiteral("src/providers.rs:212: // no timeout here\nsrc/client.rs:88: fn with_timeout")}},
                      QVariantMap{{QStringLiteral("name"), QStringLiteral("read_file")}, {QStringLiteral("state"), QStringLiteral("ok")}, {QStringLiteral("summary"), QStringLiteral("src/providers.rs")}, {QStringLiteral("result"), QStringLiteral("Read 142 lines")}},
                      QVariantMap{{QStringLiteral("name"), QStringLiteral("replace_in_file")}, {QStringLiteral("state"), QStringLiteral("ok")}, {QStringLiteral("summary"), QStringLiteral("src/providers.rs")}, {QStringLiteral("result"), QStringLiteral("Updated providers.rs (+28 -4)")}, {QStringLiteral("diffPath"), QStringLiteral("src/providers.rs")}},
                      QVariantMap{{QStringLiteral("name"), QStringLiteral("browser_open")}, {QStringLiteral("state"), QStringLiteral("ok")}, {QStringLiteral("summary"), QStringLiteral("https://docs.rs/tokio")}, {QStringLiteral("result"), QStringLiteral("Title: tokio - Rust")}},
                      QVariantMap{{QStringLiteral("name"), QStringLiteral("run_command")}, {QStringLiteral("state"), QStringLiteral("ok")}, {QStringLiteral("summary"), QStringLiteral("cargo test --workspace")}, {QStringLiteral("result"), QStringLiteral("test result: ok. 37 passed")}, {QStringLiteral("output"), QStringLiteral("running 37 tests\n...\ntest result: ok. 37 passed; 0 failed; finished in 1.74s")}},
                      QVariantMap{{QStringLiteral("name"), QStringLiteral("run_command")}, {QStringLiteral("state"), QStringLiteral("failed")}, {QStringLiteral("summary"), QStringLiteral("cargo clippy -- -D warnings")}, {QStringLiteral("result"), QStringLiteral("error: unused variable")}}}},
        {QStringLiteral("content"),
         QStringLiteral("### Live `/models` discovery\n\n"
                        "I traced the code and updated the runtime:\n\n"
                        "- **Reasoning traces** are captured from streaming deltas and stored with the session.\n"
                        "- **Live `/models`** now queries every provider you have a key for, then merges the Serika catalog.\n\n"
                        "```rust\npub async fn discover_all_models(http: &Client, cfg: &Config) -> Report {\n"
                        "    let (ollama, openai, claude) = tokio::join!(\n        fetch_ollama(http, cfg),\n        fetch_openai(http, cfg),\n        fetch_anthropic(http, cfg),\n    );\n"
                        "    Report::merge(ollama, openai, claude)\n}\n```\n\nAll tests pass.")},
        {QStringLiteral("model"), QStringLiteral("z-ai/glm-5.3-flash")}});
    // The chat then moved to Claude Code mid-conversation.
    turns.append(QVariantMap{{QStringLiteral("role"), QStringLiteral("user")},
                             {QStringLiteral("content"), QStringLiteral("Now review that change for edge cases.")}});
    turns.append(QVariantMap{{QStringLiteral("role"), QStringLiteral("switch")},
                             {QStringLiteral("from"), QStringLiteral("z-ai/glm-5.3-flash")},
                             {QStringLiteral("to"), QStringLiteral("claude-code/opus")},
                             {QStringLiteral("content"), QStringLiteral("4")}});
    turns.append(QVariantMap{{QStringLiteral("role"), QStringLiteral("assistant")},
                             {QStringLiteral("model"), QStringLiteral("claude-code/opus")},
                             {QStringLiteral("content"),
                              QStringLiteral("Two edge cases worth handling:\n\n1. A provider that times out should not block the others; `join!` already runs them together, but each fetch needs its own timeout.\n"
                                             "2. Duplicate model ids from different providers should keep the provider prefix so the picker can tell them apart.")}});
    m_view->replaceAll(turns);
    m_activeSession = QStringLiteral("a");
    // Remote sessions: this chat is shared to serika.dev and watched from a phone.
    for (QVariant &row : m_sessions) {
        QVariantMap map = row.toMap();
        if (map.value(QStringLiteral("id")).toString() == m_activeSession) {
            map.insert(QStringLiteral("shared"), true);
            row = map;
        }
    }
    m_remote = {{QStringLiteral("enabled"), true}, {QStringLiteral("shareAll"), false},
                {QStringLiteral("allowStart"), true}, {QStringLiteral("deviceName"), QStringLiteral("STUDIO-PC")},
                {QStringLiteral("customName"), QString()}, {QStringLiteral("state"), QStringLiteral("connected")},
                {QStringLiteral("viewers"), 1},
                {QStringLiteral("watched"), QVariantMap{{m_activeSession, 1}}},
                {QStringLiteral("shared"), QVariantList{m_activeSession}}};
    emit remoteChanged();
    emit activeSessionChanged();
    m_diffs = {QVariantMap{{QStringLiteral("path"), QStringLiteral("src/providers.rs")},
                           {QStringLiteral("diff"), QStringLiteral("@@ -172,6 +172,12 @@ pub async fn discover_all_models(\n-    let models = builtin_static_models();\n+    let (ollama, openai, claude) = tokio::join!(\n+        fetch_ollama(http, cfg),\n+        fetch_openai(http, cfg),\n+        fetch_anthropic(http, cfg),\n+    );\n     report\n }")}}};
    emit diffsChanged();

    // A sample page for the browser panel, drawn at 2x like a live frame on a high-DPI screen.
    const int pageW = 760, pageH = 880;
    QImage page(pageW * 2, pageH * 2, QImage::Format_RGB32);
    page.fill(QColor(QStringLiteral("#ffffff")));
    {
        QPainter painter(&page);
        painter.setRenderHint(QPainter::Antialiasing);
        painter.setRenderHint(QPainter::TextAntialiasing);
        painter.scale(2, 2);
        const auto px = [](const char *family, int size, int weight = QFont::Normal) {
            // "Segoe UI" means the system UI font: that is Segoe on Windows, and a missing font
            // elsewhere costs a slow alias search on start.
            const QString name = qstrcmp(family, "Segoe UI") == 0 ? QGuiApplication::font().family() : QString::fromLatin1(family);
            QFont font(name);
            font.setPixelSize(size);
            font.setWeight(QFont::Weight(weight));
            return font;
        };
        // Site header
        painter.fillRect(QRect(0, 0, pageW, 52), QColor(QStringLiteral("#353535")));
        painter.setFont(px("Segoe UI", 17, QFont::DemiBold));
        painter.setPen(QColor(QStringLiteral("#ffffff")));
        painter.drawText(QRect(28, 0, 120, 52), Qt::AlignLeft | Qt::AlignVCenter, QStringLiteral("Docs.rs"));
        painter.setFont(px("Segoe UI", 13));
        painter.setPen(QColor(QStringLiteral("#d4d4d4")));
        painter.drawText(QRect(120, 0, 600, 52), Qt::AlignLeft | Qt::AlignVCenter, QStringLiteral("tokio-1.47.1     Platform     Feature flags     Releases"));
        // Body
        painter.setFont(px("Segoe UI", 30, QFont::DemiBold));
        painter.setPen(QColor(QStringLiteral("#18181b")));
        painter.drawText(QRect(28, 84, 700, 44), Qt::AlignLeft | Qt::AlignVCenter, QStringLiteral("Crate tokio"));
        painter.setFont(px("Segoe UI", 15));
        painter.setPen(QColor(QStringLiteral("#3f3f46")));
        painter.drawText(QRect(28, 140, 700, 90), Qt::AlignLeft | Qt::TextWordWrap,
                         QStringLiteral("A runtime for writing reliable network applications without compromising speed. Tokio is an "
                                        "event-driven, non-blocking I/O platform for writing asynchronous applications with Rust."));
        painter.setFont(px("Segoe UI", 21, QFont::DemiBold));
        painter.setPen(QColor(QStringLiteral("#18181b")));
        painter.drawText(QRect(28, 236, 700, 36), Qt::AlignLeft | Qt::AlignVCenter, QStringLiteral("A Tour of Tokio"));
        painter.setFont(px("Segoe UI", 15));
        painter.setPen(QColor(QStringLiteral("#3f3f46")));
        painter.drawText(QRect(28, 280, 700, 70), Qt::AlignLeft | Qt::TextWordWrap,
                         QStringLiteral("Tokio consists of a number of modules that provide a range of functionality essential for "
                                        "implementing asynchronous applications in Rust: tasks, I/O, timers and synchronization."));
        painter.setPen(Qt::NoPen);
        painter.setBrush(QColor(QStringLiteral("#f6f8fa")));
        painter.drawRoundedRect(QRectF(28, 360, 704, 176), 8, 8);
        painter.setFont(px("Cascadia Mono", 13));
        painter.setPen(QColor(QStringLiteral("#24292f")));
        painter.drawText(QRect(48, 378, 670, 150), Qt::AlignLeft | Qt::AlignTop,
                         QStringLiteral("use tokio::net::TcpListener;\n\n#[tokio::main]\nasync fn main() -> std::io::Result<()> {\n"
                                        "    let listener = TcpListener::bind(\"127.0.0.1:8080\").await?;\n"
                                        "    loop {\n        let (socket, _) = listener.accept().await?;\n    }\n}"));
        painter.setFont(px("Segoe UI", 15));
        painter.setPen(QColor(QStringLiteral("#3d6aa2")));
        painter.drawText(QRect(28, 560, 700, 30), Qt::AlignLeft, QStringLiteral("Getting started   ·   Tutorial   ·   API docs   ·   Examples"));
        painter.setFont(px("Segoe UI", 21, QFont::DemiBold));
        painter.setPen(QColor(QStringLiteral("#18181b")));
        painter.drawText(QRect(28, 612, 700, 36), Qt::AlignLeft | Qt::AlignVCenter, QStringLiteral("Modules"));
        painter.setFont(px("Segoe UI", 15));
        int y = 660;
        for (const char *row : {"fs  —  Asynchronous file utilities.", "io  —  Traits, helpers, and type definitions for asynchronous I/O.",
                                "net  —  TCP/UDP/Unix bindings for tokio.", "sync  —  Synchronization primitives for use in asynchronous contexts.",
                                "time  —  Utilities for tracking time."}) {
            painter.setPen(QColor(QStringLiteral("#e4e4e7")));
            painter.drawLine(28, y, 732, y);
            painter.setPen(QColor(QStringLiteral("#3f3f46")));
            painter.drawText(QRect(28, y + 6, 700, 30), Qt::AlignLeft | Qt::AlignVCenter, s(row));
            y += 42;
        }
    }
    m_frames->set(page);
    m_browserImage = QStringLiteral("image://browser/%1").arg(++m_frameSerial);
    emit browserImageChanged();
    // Small site icons for the tab strip.
    const auto favicon = [](const char *bg, const char *letter) {
        QImage icon(32, 32, QImage::Format_ARGB32_Premultiplied);
        icon.fill(Qt::transparent);
        QPainter p(&icon);
        p.setRenderHint(QPainter::Antialiasing);
        p.setPen(Qt::NoPen);
        p.setBrush(QColor(QString::fromLatin1(bg)));
        p.drawRoundedRect(QRectF(0, 0, 32, 32), 8, 8);
        p.setPen(Qt::white);
        p.setFont(QFont(QStringLiteral("Segoe UI"), 15, QFont::Bold));
        p.drawText(QRect(0, 0, 32, 32), Qt::AlignCenter, QString::fromLatin1(letter));
        p.end();
        QByteArray png;
        QBuffer out(&png);
        out.open(QIODevice::WriteOnly);
        icon.save(&out, "PNG");
        return QStringLiteral("data:image/png;base64,") + QString::fromLatin1(png.toBase64());
    };
    m_browser = QVariantMap{{QStringLiteral("url"), QStringLiteral("https://docs.rs/tokio/latest/tokio/")},
                            {QStringLiteral("title"), QStringLiteral("tokio - Rust")},
                            {QStringLiteral("imageUrl"), m_browserImage},
                            {QStringLiteral("running"), true},
                            {QStringLiteral("width"), pageW},
                            {QStringLiteral("height"), pageH},
                            {QStringLiteral("canGoBack"), true},
                            {QStringLiteral("canGoForward"), false},
                            {QStringLiteral("loading"), true},
                            {QStringLiteral("activeTab"), QStringLiteral("t1")},
                            {QStringLiteral("agentAt"), QDateTime::currentMSecsSinceEpoch() + 60000},
                            {QStringLiteral("tabs"), QVariantList{
                                QVariantMap{{QStringLiteral("id"), QStringLiteral("t1")}, {QStringLiteral("title"), QStringLiteral("tokio - Rust")}, {QStringLiteral("url"), QStringLiteral("https://docs.rs/tokio/latest/tokio/")}, {QStringLiteral("active"), true}, {QStringLiteral("favicon"), favicon("#e57324", "D")}},
                                QVariantMap{{QStringLiteral("id"), QStringLiteral("t2")}, {QStringLiteral("title"), QStringLiteral("tokio-rs/axum: Ergonomic web framework")}, {QStringLiteral("url"), QStringLiteral("https://github.com/tokio-rs/axum")}, {QStringLiteral("active"), false}, {QStringLiteral("favicon"), favicon("#24292f", "G")}},
                                QVariantMap{{QStringLiteral("id"), QStringLiteral("t3")}, {QStringLiteral("title"), QStringLiteral("Vite + React")}, {QStringLiteral("url"), QStringLiteral("http://localhost:5173/")}, {QStringLiteral("active"), false}, {QStringLiteral("loading"), true}}}}};
    m_browserLoading = true;
    m_browserProgress = 0.62;
    // SERIKA_DEMO_BROWSER=start shows the new tab page, =missing the "no browser" page.
    const QString demoBrowser = qEnvironmentVariable("SERIKA_DEMO_BROWSER");
    if (demoBrowser == QLatin1String("start") || demoBrowser == QLatin1String("missing")) {
        m_browser.clear();
        m_browserImage.clear();
        m_browserLoading = false;
        emit browserImageChanged();
    }
    emit browserChanged();
    emit browserLoadChanged();

    // A repository with stashes per ticket, an incoming commit and two to push.
    const auto commit = [now](const char *hash, const char *subject, const char *author, qint64 ago) {
        return QVariantMap{{QStringLiteral("hash"), s(hash)}, {QStringLiteral("short"), s(hash).left(7)}, {QStringLiteral("subject"), s(subject)},
                           {QStringLiteral("author"), s(author)}, {QStringLiteral("time"), now - ago}};
    };
    const auto stash = [now](int index, const char *message, const char *branch, qint64 ago) {
        return QVariantMap{{QStringLiteral("index"), index}, {QStringLiteral("name"), QStringLiteral("stash@{%1}").arg(index)},
                           {QStringLiteral("message"), s(message)}, {QStringLiteral("branch"), s(branch)}, {QStringLiteral("time"), now - ago}};
    };
    const auto change = [](const char *path, const char *code, bool untracked) {
        return QVariantMap{{QStringLiteral("path"), s(path)}, {QStringLiteral("code"), s(code)}, {QStringLiteral("staged"), false}, {QStringLiteral("untracked"), untracked}};
    };
    m_git = QVariantMap{
        {QStringLiteral("repo"), true}, {QStringLiteral("root"), s("C:/Code/acme-api")}, {QStringLiteral("branch"), s("feature/live-models")},
        {QStringLiteral("detached"), false}, {QStringLiteral("upstream"), s("origin/feature/live-models")},
        {QStringLiteral("ahead"), 2}, {QStringLiteral("behind"), 1}, {QStringLiteral("fetchedAt"), now - 240},
        {QStringLiteral("changes"), QVariantList{change("src/providers.rs", ".M", false), change("src/client.rs", ".M", false), change("tests/models.rs", "??", true)}},
        {QStringLiteral("stashes"), QVariantList{stash(0, "ACME-142 retry uploads on 503", "main", 3600), stash(1, "ACME-157 dark mode for settings", "main", 86400 * 2),
                                                 stash(2, "ACME-163 export CSV button", "feature/reports", 86400 * 5), stash(3, "spike: streaming JSON parser", "main", 86400 * 9)}},
        {QStringLiteral("incoming"), QVariantList{commit("9f2c1aa31b", "Bump axum to 0.8", "Sam Lee", 1800)}},
        {QStringLiteral("outgoing"), QVariantList{commit("4b7e90d2c1", "Query every provider for live models", "Alex Rivera", 2400),
                                                  commit("1c0d5e7f88", "Give each provider fetch its own timeout", "Alex Rivera", 5400)}},
        {QStringLiteral("history"), QVariantList{commit("4b7e90d2c1", "Query every provider for live models", "Alex Rivera", 2400),
                                                 commit("1c0d5e7f88", "Give each provider fetch its own timeout", "Alex Rivera", 5400),
                                                 commit("77aa21c903", "Merge pull request #48 from acme/uploads", "Sam Lee", 86400),
                                                 commit("e01f9b4d22", "Add rate limiting to uploads", "Alex Rivera", 86400 * 2)}},
        {QStringLiteral("identity"), QVariantMap{{QStringLiteral("name"), s("Alex Rivera")}, {QStringLiteral("email"), s("alex@example.com")},
                                                 {QStringLiteral("account"), s("work")}}}};
    m_gitAccounts = QVariantMap{
        {QStringLiteral("accounts"), QVariantList{
            QVariantMap{{QStringLiteral("id"), s("work")}, {QStringLiteral("label"), s("Work")}, {QStringLiteral("name"), s("Alex Rivera")},
                        {QStringLiteral("email"), s("alex@example.com")}, {QStringLiteral("username"), s("alex-acme")}},
            QVariantMap{{QStringLiteral("id"), s("personal")}, {QStringLiteral("label"), s("Personal")}, {QStringLiteral("name"), s("Alex R.")},
                        {QStringLiteral("email"), s("alex.r@example.net")}, {QStringLiteral("username"), s("alexr")}}}},
        {QStringLiteral("projectDefault"), s("work")}};
    emit gitChanged();
    emit gitAccountsChanged();
}

void IpcClient::focusDiff(const QString &path) {
    emit diffFocus(path);
    emit panelRequested(QStringLiteral("changes"));
}

void IpcClient::requestPanel(const QString &which) {
    emit panelRequested(which);
}

// ---- Start-up -------------------------------------------------------------------------------

void IpcClient::noteLoaded(const QString &tag) {
    if (m_startupWaiting.isEmpty())
        return;
    QString key = tag;
    if (tag == QLatin1String("projectsCheck") || tag == QLatin1String("projectsRecheck"))
        key = QStringLiteral("projects");
    if (m_startupWaiting.remove(key))
        updateStartup();
}

void IpcClient::updateStartup() {
    static const QStringList lists{QStringLiteral("models"), QStringLiteral("projects"), QStringLiteral("sessions")};
    QString stage;
    if (m_process.state() != QProcess::Running && !m_accountLoaded)
        stage = QStringLiteral("bridge");
    else if (m_startupWaiting.contains(QStringLiteral("account")) || !m_accountLoaded)
        stage = QStringLiteral("account");
    else if (!m_signedIn || m_workspaceReady)
        stage = QStringLiteral("ready");
    else {
        for (const QString &list : lists) {
            if (m_startupWaiting.contains(list)) {
                stage = list;
                break;
            }
        }
        if (stage.isEmpty()) {
            m_workspaceReady = true;
            stage = QStringLiteral("ready");
        } else if (!m_startupGrace.isActive()) {
            m_startupGrace.start();
        }
    }
    if (stage == QLatin1String("ready"))
        m_startupGrace.stop();
    m_startupStage = stage;
    emit startupChanged();
}

double IpcClient::startupProgress() const {
    if (m_startupStage == QLatin1String("ready"))
        return 1.0;
    if (m_startupStage == QLatin1String("bridge"))
        return 0.1;
    if (m_startupStage == QLatin1String("account"))
        return 0.3;
    int left = 0;
    for (const char *list : {"models", "projects", "sessions"})
        left += m_startupWaiting.contains(QString::fromLatin1(list)) ? 1 : 0;
    return 0.45 + 0.5 * (3 - left) / 3.0;
}

void IpcClient::restartBridge() {
    m_restarting = true;
    if (m_process.state() != QProcess::NotRunning) {
        m_process.kill();
        m_process.waitForFinished(1500);
    }
    m_restarting = false;
    m_buffer.clear();
    m_tags.clear();
    // Chats that were running went with the old process.
    for (auto it = m_runs.begin(); it != m_runs.end(); ++it) {
        if (it->model && it->model != m_view)
            it->model->deleteLater();
    }
    m_runs.clear();
    m_viewRun.clear();
    emit liveChatsChanged();
    if (m_running)
        setRunning(false);
    if (!m_approval.isEmpty()) {
        m_approval.clear();
        emit approvalChanged();
    }
    m_browserQueue.clear();
    m_browserInFlight = false;
    m_browserStreaming = false;   // asked for again when the new process starts
    m_pendingMove = QJsonObject();
    m_wheelDx = m_wheelDy = 0;
    m_gitBusy.clear();
    m_startupWaiting.clear();
    m_bridgeError.clear();
    emit bridgeErrorChanged();
    m_startupStage = QStringLiteral("bridge");
    emit startupChanged();
    // A moment for the old process to let go of its files before the new one opens them.
    QTimer::singleShot(150, this, &IpcClient::startProcess);
}

// ---- Project picker ---------------------------------------------------------------------------

void IpcClient::suggestProjects(bool refresh) {
    m_suggestionsLoading = true;
    emit suggestionsChanged();
    if (m_demo) {
        QTimer::singleShot(refresh ? 900 : 450, this, &IpcClient::demoSuggestions);
        return;
    }
    request(QStringLiteral("projects.suggest"), {{QStringLiteral("refresh"), refresh}}, QStringLiteral("suggest"));
}

void IpcClient::demoSuggestions() {
    const qint64 now = QDateTime::currentSecsSinceEpoch();
    const auto repo = [now](const char *path, const char *branch, qint64 ago) {
        const QString p = s(path);
        return QVariantMap{{QStringLiteral("path"), p}, {QStringLiteral("name"), p.section(QLatin1Char('/'), -1)},
                           {QStringLiteral("branch"), s(branch)}, {QStringLiteral("modified"), now - ago}};
    };
    m_suggestions = {repo("C:/Users/alex/Documents/GitHub/serika-ui", "main", 3600 * 3),
                     repo("C:/Users/alex/Documents/GitHub/dotfiles", "master", 86400 * 2),
                     repo("C:/Users/alex/dev/rust-playground", "feat/async-traits", 86400 * 6),
                     repo("C:/Users/alex/source/repos/tauri-notes", "main", 86400 * 19),
                     repo("C:/Users/alex/Code/advent-of-code", "2026", 86400 * 45),
                     repo("C:/Users/alex/Documents/GitHub/blog", "drafts", 86400 * 90)};
    // Keyed by path here; the agent keys them like projects.list's "key".
    m_projectBranches = {{QStringLiteral("C:/Code/acme-api"), s("feat/live-models")},
                         {QStringLiteral("C:/Code/storefront"), s("main")},
                         {QStringLiteral("C:/Code/pomodoro"), s("dev")}};
    m_scanRoots = {s("C:/Users/alex/Documents/GitHub"), s("C:/Users/alex/source/repos"), s("C:/Users/alex/dev"), s("C:/Code")};
    m_defaultProjectParent = s("C:/Users/alex/Documents/GitHub");
    m_suggestionsLoading = false;
    emit suggestionsChanged();
}

void IpcClient::createProjectFolder(const QString &parent, const QString &name, bool gitInit) {
    if (m_demo) {
        const QString path = QDir::cleanPath(parent + QLatin1Char('/') + name.trimmed());
        QTimer::singleShot(450, this, [this, path]() {
            emit projectFolderResult(true, path);
            openProject(path);
        });
        return;
    }
    request(QStringLiteral("projects.createFolder"),
            {{QStringLiteral("parent"), parent}, {QStringLiteral("name"), name}, {QStringLiteral("git"), gitInit}},
            QStringLiteral("createFolder"));
}

void IpcClient::setCloneState(const QVariantMap &changes) {
    for (auto it = changes.begin(); it != changes.end(); ++it)
        m_cloneState.insert(it.key(), it.value());
    emit cloneStateChanged();
}

void IpcClient::cloneProject(const QString &url, const QString &parent, const QString &name) {
    if (m_cloneState.value(QStringLiteral("running")).toBool())
        return;
    const QString id = QUuid::createUuid().toString(QUuid::WithoutBraces);
    m_cloneState = {{QStringLiteral("id"), id}, {QStringLiteral("running"), true}, {QStringLiteral("phase"), QString()},
                    {QStringLiteral("percent"), -1}, {QStringLiteral("overall"), 0.0}, {QStringLiteral("line"), QString()},
                    {QStringLiteral("error"), QString()}, {QStringLiteral("path"), QString()}, {QStringLiteral("done"), false},
                    {QStringLiteral("cancelled"), false}, {QStringLiteral("url"), url}};
    emit cloneStateChanged();
    if (m_demo) {
        // A pretend clone that takes about twelve seconds, for screenshots.
        const QString path = QDir::cleanPath(parent + QLatin1Char('/') + name);
        delete m_demoClone;
        m_demoClone = new QTimer(this);
        m_demoClone->setInterval(100);
        // An address with "missing" in it fails the way git does, to show the error state.
        const bool fails = url.contains(QLatin1String("missing"));
        connect(m_demoClone, &QTimer::timeout, this, [this, path, fails, url]() {
            if (fails && m_cloneState.value(QStringLiteral("overall")).toDouble() >= 0.02) {
                m_demoClone->stop();
                setCloneState({{QStringLiteral("running"), false},
                               {QStringLiteral("error"), QStringLiteral("remote: Repository not found.\nfatal: repository '%1/' not found").arg(url)}});
                return;
            }
            const double overall = qMin(1.0, m_cloneState.value(QStringLiteral("overall")).toDouble() + 0.008);
            struct Phase { const char *name; double start, span; };
            static const Phase phases[] = {{"Enumerating objects", 0, 0.02}, {"Counting objects", 0.02, 0.04},
                                           {"Compressing objects", 0.06, 0.06}, {"Receiving objects", 0.12, 0.68},
                                           {"Resolving deltas", 0.8, 0.12}, {"Updating files", 0.92, 0.08}};
            const Phase *phase = &phases[0];
            for (const Phase &p : phases)
                if (overall >= p.start)
                    phase = &p;
            const int percent = qBound(0, int((overall - phase->start) / phase->span * 100), 100);
            const int total = 4812;
            QString line = QStringLiteral("%1: %2% (%3/%4)").arg(s(phase->name)).arg(percent).arg(total * percent / 100).arg(total);
            if (qstrcmp(phase->name, "Receiving objects") == 0)
                line += QStringLiteral(", %1 MiB | 3.12 MiB/s").arg(QString::number(18.4 * percent / 100, 'f', 2));
            setCloneState({{QStringLiteral("phase"), s(phase->name)}, {QStringLiteral("percent"), percent},
                           {QStringLiteral("overall"), overall}, {QStringLiteral("line"), line}});
            if (overall >= 1.0) {
                m_demoClone->stop();
                setCloneState({{QStringLiteral("running"), false}, {QStringLiteral("done"), true}, {QStringLiteral("path"), path}});
                openProject(path);
            }
        });
        m_demoClone->start();
        return;
    }
    request(QStringLiteral("projects.clone"),
            {{QStringLiteral("id"), id}, {QStringLiteral("url"), url}, {QStringLiteral("parent"), parent}, {QStringLiteral("name"), name}},
            QStringLiteral("clone#") + id);
}

void IpcClient::cancelClone() {
    if (!m_cloneState.value(QStringLiteral("running")).toBool())
        return;
    if (m_demoClone)
        m_demoClone->stop();
    else
        request(QStringLiteral("projects.cloneCancel"), {{QStringLiteral("id"), m_cloneState.value(QStringLiteral("id")).toString()}},
                QStringLiteral("cloneCancel"));
    setCloneState({{QStringLiteral("running"), false}, {QStringLiteral("cancelled"), true}});
}

void IpcClient::resetClone() {
    if (m_cloneState.value(QStringLiteral("running")).toBool())
        return;
    m_cloneState.clear();
    emit cloneStateChanged();
}

void IpcClient::handlePickerAnswer(const QString &tag, const QJsonObject &obj) {
    const bool ok = obj.value(QStringLiteral("ok")).toBool();
    const QString error = obj.value(QStringLiteral("error")).toString();
    const QJsonObject result = obj.value(QStringLiteral("result")).toObject();
    if (tag == QLatin1String("suggest")) {
        if (ok) {
            m_suggestions = result.value(QStringLiteral("repos")).toArray().toVariantList();
            m_projectBranches = result.value(QStringLiteral("branches")).toObject().toVariantMap();
            m_scanRoots = result.value(QStringLiteral("roots")).toArray().toVariantList();
            m_defaultProjectParent = result.value(QStringLiteral("defaultParent")).toString();
        }
        m_suggestionsLoading = false;
        emit suggestionsChanged();
    } else if (tag == QLatin1String("createFolder")) {
        const QString path = result.value(QStringLiteral("path")).toString();
        emit projectFolderResult(ok, ok ? path : error);
        if (ok)
            openProject(path);
    } else {
        // A clone you cancelled (or one from before) is not the one on screen.
        if (tag.mid(6) != m_cloneState.value(QStringLiteral("id")).toString())
            return;
        if (ok) {
            const QString path = result.value(QStringLiteral("path")).toString();
            setCloneState({{QStringLiteral("running"), false}, {QStringLiteral("done"), true}, {QStringLiteral("path"), path},
                           {QStringLiteral("overall"), 1.0}});
            openProject(path);
        } else if (!m_cloneState.value(QStringLiteral("cancelled")).toBool()) {
            const bool cancelled = error == QLatin1String("cancelled");
            setCloneState({{QStringLiteral("running"), false}, {QStringLiteral("cancelled"), cancelled},
                           {QStringLiteral("error"), cancelled ? QString() : error}});
        }
    }
}

void IpcClient::openProject(const QString &path) {
    if (path.isEmpty())
        return;
    if (!m_demo) {
        addProject(QUrl::fromLocalFile(path));
        return;
    }
    // Sample data: pretend the folder is there.
    const QString name = folderName(path);
    QVariantList list;
    list.append(QVariantMap{{QStringLiteral("path"), path}, {QStringLiteral("name"), name}, {QStringLiteral("exists"), true},
                            {QStringLiteral("sessionCount"), 0}, {QStringLiteral("current"), true},
                            {QStringLiteral("lastUsed"), QDateTime::currentSecsSinceEpoch()}});
    for (const QVariant &item : std::as_const(m_projects)) {
        QVariantMap row = item.toMap();
        if (QDir::cleanPath(row.value(QStringLiteral("path")).toString()).compare(QDir::cleanPath(path), Qt::CaseInsensitive) == 0)
            continue;
        row.insert(QStringLiteral("current"), false);
        list.append(row);
    }
    m_projects = list;
    m_projectName = name;
    m_projectPath = path;
    emit projectsChanged();
    emit settingsChanged();
    newChat();
}

QString IpcClient::localPath(const QUrl &url) const {
    return url.isLocalFile() ? QDir::toNativeSeparators(url.toLocalFile()) : url.toString();
}

QUrl IpcClient::folderUrl(const QString &path) const {
    return path.isEmpty() ? QUrl() : QUrl::fromLocalFile(path);
}
