#pragma once

#include <functional>

#include <QHash>
#include <QImage>
#include <QMutex>
#include <QQuickImageProvider>
#include <QSet>
#include <QJsonObject>
#include <QObject>
#include <QProcess>
#include <QThreadPool>
#include <QTimer>
#include <QUrl>
#include <QVariantList>
#include <QVariantMap>

#include "turnmodel.h"

/// The browser's latest frame for QML ("image://browser/<n>"). Decoded once when it arrives
/// and handed over synchronously, so the page never goes blank between two frames (a data:
/// URL is decoded in the background, and the Image is empty until it is done).
class BrowserFrames : public QQuickImageProvider {
public:
    BrowserFrames() : QQuickImageProvider(QQuickImageProvider::Image) {}
    void set(const QImage &image) {
        QMutexLocker lock(&m_mutex);
        m_image = image;
    }
    QImage requestImage(const QString &, QSize *size, const QSize &) override {
        QMutexLocker lock(&m_mutex);
        if (size)
            *size = m_image.size();
        return m_image;
    }

private:
    QMutex m_mutex;
    QImage m_image;
};

/// Bridge between the QML interface and `serika ipc`, the Rust agent runtime.
class IpcClient : public QObject {
    Q_OBJECT
    // Account
    Q_PROPERTY(bool signedIn READ signedIn NOTIFY accountChanged)
    Q_PROPERTY(QString username READ username NOTIFY accountChanged)
    Q_PROPERTY(QString email READ email NOTIFY accountChanged)
    Q_PROPERTY(QString plan READ plan NOTIFY accountChanged)
    Q_PROPERTY(bool isPremium READ isPremium NOTIFY accountChanged)
    Q_PROPERTY(QString periodEnd READ periodEnd NOTIFY accountChanged)
    Q_PROPERTY(QString avatarUrl READ avatarUrl NOTIFY accountChanged)
    Q_PROPERTY(double sessionPercent READ sessionPercent NOTIFY accountChanged)
    Q_PROPERTY(QString sessionResetsAt READ sessionResetsAt NOTIFY accountChanged)
    Q_PROPERTY(double weeklyPercent READ weeklyPercent NOTIFY accountChanged)
    Q_PROPERTY(QString weeklyResetsAt READ weeklyResetsAt NOTIFY accountChanged)
    Q_PROPERTY(double sessionUsed READ sessionUsed NOTIFY accountChanged)
    Q_PROPERTY(double sessionLimit READ sessionLimit NOTIFY accountChanged)
    Q_PROPERTY(double weeklyUsed READ weeklyUsed NOTIFY accountChanged)
    Q_PROPERTY(double weeklyLimit READ weeklyLimit NOTIFY accountChanged)
    Q_PROPERTY(bool accountLoaded READ accountLoaded NOTIFY accountChanged)
    // Login artwork
    Q_PROPERTY(QString artUrl READ artUrl NOTIFY artChanged)
    Q_PROPERTY(QString artArtist READ artArtist NOTIFY artChanged)
    // Models and providers
    Q_PROPERTY(QString selectedModel READ selectedModel NOTIFY modelsChanged)
    Q_PROPERTY(QString selectedModelName READ selectedModelName NOTIFY modelsChanged)
    Q_PROPERTY(QString selectedProvider READ selectedProvider NOTIFY modelsChanged)
    Q_PROPERTY(QVariantList freeModels READ freeModels NOTIFY modelsChanged)
    Q_PROPERTY(QVariantList premiumModels READ premiumModels NOTIFY modelsChanged)
    Q_PROPERTY(QVariantList providers READ providers NOTIFY providersChanged)
    Q_PROPERTY(bool providersLoading READ providersLoading NOTIFY providersChanged)
    // Settings and language
    Q_PROPERTY(QVariantMap settings READ settings NOTIFY settingsChanged)
    Q_PROPERTY(QVariantMap ui READ ui NOTIFY uiChanged)
    Q_PROPERTY(QString locale READ locale NOTIFY settingsChanged)
    Q_PROPERTY(QString theme READ theme NOTIFY settingsChanged)
    Q_PROPERTY(QString projectName READ projectName NOTIFY settingsChanged)
    Q_PROPERTY(QString projectPath READ projectPath NOTIFY settingsChanged)
    Q_PROPERTY(QString version READ version NOTIFY settingsChanged)
    Q_PROPERTY(QString permissionMode READ permissionMode NOTIFY settingsChanged)
    Q_PROPERTY(QVariantMap strings READ strings NOTIFY stringsChanged)
    Q_PROPERTY(QVariantList locales READ locales NOTIFY stringsChanged)
    Q_PROPERTY(QVariantMap updateInfo READ updateInfo NOTIFY updateInfoChanged)
    // Chat
    Q_PROPERTY(QVariantList projects READ projects NOTIFY projectsChanged)
    Q_PROPERTY(QVariantList sessions READ sessions NOTIFY sessionsChanged)
    Q_PROPERTY(QString activeSession READ activeSession NOTIFY activeSessionChanged)
    Q_PROPERTY(QObject *turns READ turns NOTIFY turnsModelChanged)
    Q_PROPERTY(QVariantMap liveChats READ liveChats NOTIFY liveChatsChanged)
    Q_PROPERTY(QVariantList diffs READ diffs NOTIFY diffsChanged)
    Q_PROPERTY(QVariantList agents READ agents NOTIFY agentsChanged)
    Q_PROPERTY(QVariantList terminals READ terminals NOTIFY terminalsChanged)
    Q_PROPERTY(QVariantMap git READ git NOTIFY gitChanged)
    Q_PROPERTY(QVariantList gitBranches READ gitBranches NOTIFY gitBranchesChanged)
    Q_PROPERTY(QVariantList drafts READ drafts NOTIFY draftsChanged)
    Q_PROPERTY(QString currentDraft READ currentDraft NOTIFY draftsChanged)
    Q_PROPERTY(QVariantMap gitAccounts READ gitAccounts NOTIFY gitAccountsChanged)
    Q_PROPERTY(QVariantMap mcp READ mcp NOTIFY mcpChanged)
    // Remote sessions (Settings › Remote): state, viewers, which chats are shared.
    Q_PROPERTY(QVariantMap remote READ remote NOTIFY remoteChanged)
    Q_PROPERTY(QVariantList skills READ skills NOTIFY skillsChanged)
    Q_PROPERTY(QString browserImage READ browserImage NOTIFY browserImageChanged)
    Q_PROPERTY(bool folderMissing READ folderMissing NOTIFY activeSessionChanged)
    Q_PROPERTY(QString folderMissingPath READ folderMissingPath NOTIFY activeSessionChanged)
    Q_PROPERTY(bool projectsChecking READ projectsChecking NOTIFY projectsChanged)
    Q_PROPERTY(QVariantList attachments READ attachments NOTIFY attachmentsChanged)
    Q_PROPERTY(bool running READ running NOTIFY runningChanged)
    Q_PROPERTY(QVariantList queue READ queue NOTIFY queueChanged)
    Q_PROPERTY(bool queuePaused READ queuePaused NOTIFY queueChanged)
    Q_PROPERTY(qint64 queueResumeAt READ queueResumeAt NOTIFY queueChanged)
    Q_PROPERTY(QString status READ status NOTIFY statusChanged)
    Q_PROPERTY(QString notice READ notice NOTIFY noticeChanged)
    // Something just happened that can be taken back ("Chat deleted"); empty when nothing can.
    Q_PROPERTY(QString undoText READ undoText NOTIFY undoChanged)
    // Chats whose messages match the sidebar search: id -> snippet of where it matched.
    Q_PROPERTY(QVariantMap searchHits READ searchHits NOTIFY searchChanged)
    Q_PROPERTY(QVariantMap approval READ approval NOTIFY approvalChanged)
    Q_PROPERTY(bool planMode READ planMode WRITE setPlanMode NOTIFY planModeChanged)
    // Serika Pilot (computer control) for the next message of this chat.
    Q_PROPERTY(bool pilotMode READ pilotMode WRITE setPilotMode NOTIFY pilotModeChanged)
    // The serika.dev character the agent plays in this chat ({} for none), in full as
    // persona.get returns it. Sent with every message; persona.cpp picks it.
    Q_PROPERTY(QVariantMap persona READ persona NOTIFY personaChanged)
    Q_PROPERTY(QString bridgeError READ bridgeError NOTIFY bridgeErrorChanged)
    // Start-up, for the splash: "bridge", "account", "models", "projects", "sessions", "ready".
    Q_PROPERTY(QString startupStage READ startupStage NOTIFY startupChanged)
    Q_PROPERTY(double startupProgress READ startupProgress NOTIFY startupChanged)
    // Signed in and the first chats, projects and models are here (or took too long to wait for).
    Q_PROPERTY(bool workspaceReady READ workspaceReady NOTIFY startupChanged)
    // Project picker
    Q_PROPERTY(QVariantList suggestions READ suggestions NOTIFY suggestionsChanged)
    Q_PROPERTY(bool suggestionsLoading READ suggestionsLoading NOTIFY suggestionsChanged)
    Q_PROPERTY(QVariantMap projectBranches READ projectBranches NOTIFY suggestionsChanged)
    Q_PROPERTY(QVariantList scanRoots READ scanRoots NOTIFY suggestionsChanged)
    Q_PROPERTY(QString defaultProjectParent READ defaultProjectParent NOTIFY suggestionsChanged)
    Q_PROPERTY(QVariantMap cloneState READ cloneState NOTIFY cloneStateChanged)
    // Browser
    Q_PROPERTY(QVariantMap browser READ browser NOTIFY browserChanged)
    Q_PROPERTY(bool browserBusy READ browserBusy NOTIFY browserChanged)
    Q_PROPERTY(QString browserError READ browserError NOTIFY browserChanged)
    // The page in front is loading, and roughly how far along (0..1), from the browser's own events.
    Q_PROPERTY(bool browserLoading READ browserLoading NOTIFY browserLoadChanged)
    Q_PROPERTY(double browserProgress READ browserProgress NOTIFY browserLoadChanged)
    // CSS cursor under the mouse on the page ("pointer", "text", ...).
    Q_PROPERTY(QString browserCursor READ browserCursor NOTIFY browserCursorChanged)
    // Browsers found on this machine: {browsers: [{name, path}], detected, detectedName, profile}.
    Q_PROPERTY(QVariantMap browserInstalls READ browserInstalls NOTIFY browserInstallsChanged)

public:
    explicit IpcClient(bool demo = false, QObject *parent = nullptr);
    // Serves browser frames to QML; the engine takes ownership when it is added.
    BrowserFrames *browserFrames() { return m_frames; }
    ~IpcClient() override;

    bool signedIn() const { return m_signedIn; }
    QString username() const { return m_username; }
    QString email() const { return m_email; }
    QString plan() const { return m_plan; }
    bool isPremium() const { return m_isPremium; }
    QString periodEnd() const { return m_periodEnd; }
    QString avatarUrl() const { return m_avatarUrl; }
    double sessionPercent() const { return m_sessionPercent; }
    QString sessionResetsAt() const { return m_sessionResetsAt; }
    double weeklyPercent() const { return m_weeklyPercent; }
    double sessionUsed() const { return m_sessionUsed; }
    double sessionLimit() const { return m_sessionLimit; }
    double weeklyUsed() const { return m_weeklyUsed; }
    double weeklyLimit() const { return m_weeklyLimit; }
    QString weeklyResetsAt() const { return m_weeklyResetsAt; }
    bool accountLoaded() const { return m_accountLoaded; }
    QString artUrl() const { return m_artUrl; }
    QString artArtist() const { return m_artArtist; }
    QString selectedModel() const { return m_selectedModel; }
    QString selectedModelName() const;
    QString selectedProvider() const;
    QVariantList freeModels() const { return m_freeModels; }
    QVariantList premiumModels() const { return m_premiumModels; }
    QVariantList providers() const { return m_providers; }
    bool providersLoading() const { return m_providersLoading; }
    QVariantMap settings() const { return m_settings; }
    QVariantMap ui() const { return m_ui; }
    QString locale() const { return m_locale; }
    QString theme() const { return m_theme; }
    QString projectName() const { return m_projectName; }
    QString projectPath() const { return m_projectPath; }
    QString version() const { return m_version; }
    QString permissionMode() const;
    QVariantMap strings() const { return m_strings; }
    QVariantList locales() const { return m_locales; }
    QVariantMap updateInfo() const { return m_updateInfo; }
    QVariantList projects() const { return m_projects; }
    QVariantList sessions() const { return m_sessions; }
    QString activeSession() const { return m_activeSession; }
    QObject *turns() { return m_view; }
    QVariantMap liveChats() const;
    QVariantList diffs() const { return m_diffs; }
    QVariantList attachments() const { return m_attachments; }
    QVariantList queue() const { return m_queue; }
    QVariantList agents() const { return m_agents; }
    QVariantList terminals() const { return m_terminals; }
    QVariantMap git() const { return m_git; }
    QVariantList gitBranches() const { return m_gitBranches; }
    QVariantList drafts() const;
    QString currentDraft() const { return m_draftKey; }
    QVariantMap gitAccounts() const { return m_gitAccounts; }
    QVariantMap mcp() const { return m_mcp; }
    QVariantMap remote() const { return m_remote; }
    // Remote sessions: turn on/off and change Settings › Remote; share one chat to serika.dev.
    Q_INVOKABLE void configureRemote(const QVariantMap &changes);
    Q_INVOKABLE void shareSession(const QString &id, bool on);
    QVariantList skills() const { return m_skills; }
    QString browserImage() const { return m_browserImage; }
    bool folderMissing() const { return m_folderMissing; }
    QString folderMissingPath() const { return m_folderMissingPath; }
    bool projectsChecking() const { return m_projectsChecking; }
    bool queuePaused() const { return m_queuePaused; }
    qint64 queueResumeAt() const { return m_queueResumeAt; }
    bool running() const { return m_running; }
    QString status() const { return m_status; }
    QString notice() const { return m_notice; }
    QVariantMap approval() const { return m_approval; }
    bool planMode() const { return m_planMode; }
    bool pilotMode() const { return m_pilotMode; }
    void setPilotMode(bool on);
    QVariantMap persona() const { return m_persona; }
    void setPersona(const QVariantMap &persona);
    bool isDemo() const { return m_demo; }
    QString bridgeError() const { return m_bridgeError; }
    QString startupStage() const { return m_startupStage; }
    double startupProgress() const;
    bool workspaceReady() const { return m_workspaceReady; }
    QVariantList suggestions() const { return m_suggestions; }
    bool suggestionsLoading() const { return m_suggestionsLoading; }
    QVariantMap projectBranches() const { return m_projectBranches; }
    QVariantList scanRoots() const { return m_scanRoots; }
    QString defaultProjectParent() const { return m_defaultProjectParent; }
    QVariantMap cloneState() const { return m_cloneState; }
    QVariantMap browser() const { return m_browser; }
    bool browserBusy() const { return m_browserBusy; }
    QString browserError() const { return m_browserError; }
    bool browserLoading() const { return m_browserLoading; }
    double browserProgress() const { return m_browserProgress; }
    QString browserCursor() const { return m_browserCursor; }
    QVariantMap browserInstalls() const { return m_browserInstalls; }

    void setPlanMode(bool on);

    Q_INVOKABLE void login(const QString &email, const QString &password, const QString &twoFactor);
    Q_INVOKABLE void registerAccount(const QString &username, const QString &email, const QString &password, const QString &dateOfBirth);
    Q_INVOKABLE void requestMagicLink(const QString &email);
    Q_INVOKABLE void consumeMagicLink(const QString &token, const QString &twoFactor);
    Q_INVOKABLE void logout();
    Q_INVOKABLE void refresh();
    // Ask Serika for the model list again, straight from the server (models edited in the
    // staff dashboard show up without a restart). Skipped if it was fetched within `minAgeMs`.
    Q_INVOKABLE void refreshModels(int minAgeMs = 20000);
    Q_INVOKABLE void send(const QString &prompt);
    Q_INVOKABLE void addAttachments(const QList<QUrl> &urls);
    Q_INVOKABLE bool pasteAttachments();
    Q_INVOKABLE void removeAttachment(int index);
    Q_INVOKABLE void clearAttachments();
    Q_INVOKABLE void cancel();
    Q_INVOKABLE void openSession(const QString &id);
    Q_INVOKABLE void newChat();
    Q_INVOKABLE void newChatIn(const QString &folder);
    Q_INVOKABLE void renameSession(const QString &id, const QString &title);
    Q_INVOKABLE void deleteSession(const QString &id);
    // Thread inbox (like T3 Code). Settle = you have dealt with it: it moves to the settled shelf
    // until your next message in it. Snooze hides it until `untilSecs` (0 wakes it now).
    Q_INVOKABLE void settleSession(const QString &id, bool settled = true);
    Q_INVOKABLE void pinSession(const QString &id, bool pinned = true);
    Q_INVOKABLE void snoozeSession(const QString &id, qint64 untilSecs);
    // Settle and, if it is the chat on screen, open the next thread in that project that still
    // needs you (or a new chat when none is left).
    Q_INVOKABLE void settleAndAdvance(const QString &id);
    Q_INVOKABLE void undo();
    // Search inside chats (titles are matched in QML); results arrive in searchHits.
    Q_INVOKABLE void searchChats(const QString &query);
    // Move a chat to another folder; the chat on screen switches folder with it.
    Q_INVOKABLE void moveSession(const QString &id, const QString &project);
    Q_INVOKABLE void pinProject(const QString &path, bool pinned = true);
    Q_INVOKABLE void renameProject(const QString &path, const QString &name);
    // The sidebar's folders in a new order (top first); `pinned` are the ones pinned afterwards.
    Q_INVOKABLE void reorderProjects(const QStringList &paths, const QStringList &pinned);
    QString undoText() const { return m_undoText; }
    QVariantMap searchHits() const { return m_searchHits; }
    Q_INVOKABLE void chooseModel(const QString &id);
    Q_INVOKABLE void setLocale(const QString &code);
    Q_INVOKABLE void setTheme(const QString &name);
    Q_INVOKABLE void setSetting(const QString &key, const QVariant &value);
    Q_INVOKABLE void setUi(const QString &key, const QVariant &value);
    Q_INVOKABLE void addProject(const QUrl &folder);
    Q_INVOKABLE void removeProject(const QString &path);
    // See again which project folders are there. manual: say what was found.
    Q_INVOKABLE void checkProjects(bool manual = false);
    // A project's folder moved: point it at the new place. Its chats follow.
    Q_INVOKABLE void relocateProject(const QString &from, const QUrl &to);
    // Where to start looking for a moved folder: the closest parent that still exists.
    Q_INVOKABLE QUrl nearestFolder(const QString &path) const;
    Q_INVOKABLE void refreshProviders(bool force = false);
    Q_INVOKABLE void probeClaudeUsage();
    Q_INVOKABLE void checkUpdates();
    Q_INVOKABLE void resolveApproval(bool allow);
    // Serika Pilot's requests (pilot.stop, pilot.speed, approval.resolve, …). The answer comes
    // back as pilotEvent {kind: "reply", method, ok, result}.
    Q_INVOKABLE void pilotCall(const QString &method, const QVariantMap &params = {});
    // Voice control's requests (voice.start, voice.install, …); answers come back as
    // voiceEvent {kind: "reply", method, ok, error, result}.
    void voiceCall(const QString &method, const QVariantMap &params = {});
    // Turn Pilot on after the usage warning was accepted; `dontAskAgain` remembers it.
    Q_INVOKABLE void confirmPilotMode(bool dontAskAgain);
    Q_INVOKABLE void stopChat(const QString &sessionId);
    // Git panel
    Q_INVOKABLE void gitRefresh();
    // paths: for stash.push, stash only these files (relative to the repository root).
    Q_INVOKABLE void gitAction(const QString &action, int index = -1, const QString &message = QString(), const QString &label = QString(),
                               const QStringList &paths = QStringList());
    Q_INVOKABLE void gitBranchesRefresh();
    Q_INVOKABLE void gitAccountsRefresh();
    Q_INVOKABLE void gitAccountSave(const QVariantMap &account);
    Q_INVOKABLE void gitAccountRemove(const QString &id);
    Q_INVOKABLE void gitAccountUse(const QString &id, bool makeDefault);
    Q_INVOKABLE void gitAccountDefault(const QString &project, const QString &id);
    // Project settings: how a project commits and signs in to its remote
    Q_INVOKABLE void gitRemoteAuth(const QString &project);
    Q_INVOKABLE void projectDetails(const QString &project);
    // Unsent text, per chat; a new chat is a draft in the sidebar until its first message.
    Q_INVOKABLE void setDraftText(const QString &text);
    Q_INVOKABLE QString draftText() const;
    Q_INVOKABLE void projectCreateInstructions(const QString &project);
    Q_INVOKABLE void gitSetLogin(const QString &project, const QString &login);
    Q_INVOKABLE void gitApplyAccountIn(const QString &project, const QString &id);
    Q_INVOKABLE void gitStashDiff(int index);
    Q_INVOKABLE void gitCommitDiff(const QString &hash);
    Q_INVOKABLE void gitFileDiff(const QString &path, bool untracked);
    // A conflicted file split into the places that need a decision (gitConflictReady).
    Q_INVOKABLE void gitConflictFile(const QString &path);
    // Put text in the composer, ready to send or edit.
    Q_INVOKABLE void fillComposer(const QString &text) { emit composerFill(text); }
    Q_INVOKABLE bool exportMarkdown(const QUrl &file);
    Q_INVOKABLE void copyText(const QString &text);
    Q_INVOKABLE void browserOpen(const QString &url);
    Q_INVOKABLE void browserBack();
    Q_INVOKABLE void browserForward();
    Q_INVOKABLE void browserReload();
    Q_INVOKABLE void browserStop();
    Q_INVOKABLE void browserClick(double x, double y);
    // Wheel turns are merged and sent at most ~60 times a second.
    Q_INVOKABLE void browserWheel(double x, double y, double dy, double dx = 0, int modifiers = 0);
    Q_INVOKABLE void browserInput(const QString &key, const QString &text);
    // A key from the panel: a key name ("enter", or a letter with Ctrl/Cmd), typed text, and
    // DevTools modifier bits (Alt 1, Ctrl 2, Meta/Cmd 4, Shift 8). Sent at once, in order.
    Q_INVOKABLE void browserKey(const QString &key, const QString &text, int modifiers = 0);
    Q_INVOKABLE void browserCut();
    // Which browsers are installed (browserInstalls), for Settings and the "no browser" page.
    Q_INVOKABLE void browserDetect();
    Q_INVOKABLE void browserClose();
    // Turn actions. `row` is the turn's row in the thread.
    Q_INVOKABLE void rewindTo(int row);
    Q_INVOKABLE void editMessage(int row);
    Q_INVOKABLE void retryTurn(int row);
    Q_INVOKABLE void forkFrom(int row);
    Q_INVOKABLE void deleteTurn(int row);
    Q_INVOKABLE bool canRewindTo(int row) const;
    // Messages typed while a reply is running wait here and go out one by one.
    Q_INVOKABLE void removeQueued(int index);
    Q_INVOKABLE void moveQueued(int index, int delta);
    Q_INVOKABLE void editQueued(int index);
    Q_INVOKABLE void sendQueuedNow(int index);
    Q_INVOKABLE void resumeQueue();
    Q_INVOKABLE void resumeQueueAt(qint64 epochSecs);
    Q_INVOKABLE void clearQueue();
    Q_INVOKABLE QString modelName(const QString &id) const;
    Q_INVOKABLE QString lastReplyModel() const;
    // The reply on screen as it streams (tool fences already taken out), for spoken replies.
    Q_INVOKABLE QString lastAssistantText();
    int assistantSerial() const { return m_assistantSerial; }
    Q_INVOKABLE void revealFile(const QString &path);
    // Terminal panel
    Q_INVOKABLE void terminalOpen(const QString &cwd = QString());
    Q_INVOKABLE void terminalRun(const QString &id, const QString &command);
    Q_INVOKABLE void terminalInterrupt(const QString &id);
    Q_INVOKABLE void terminalClose(const QString &id);
    Q_INVOKABLE QString terminalText(const QString &id) const;
    Q_INVOKABLE void terminalClear(const QString &id);
    // Browser: live picture, raw mouse, clipboard
    Q_INVOKABLE void browserStream(bool on);
    // Moves are merged to the latest and sent at most ~60 times a second; presses go at once.
    Q_INVOKABLE void browserMouse(const QString &type, double x, double y, const QString &button, int buttons, int clicks,
                                  int modifiers = 0);
    Q_INVOKABLE void browserCopy();
    Q_INVOKABLE void browserPaste();
    Q_INVOKABLE void browserSelectAll();
    // MCP servers and skills
    Q_INVOKABLE void mcpRefresh();
    Q_INVOKABLE void mcpConnect(const QString &name);
    Q_INVOKABLE void mcpToggle(const QString &name, bool enabled);
    Q_INVOKABLE void mcpSave(const QString &name, const QString &definition);
    Q_INVOKABLE void mcpRemove(const QString &name);
    // Connectors (Settings → Connectors): the gallery, sign-in, tools, custom servers, import.
    Q_INVOKABLE void connectorAdd(const QString &id, const QString &token);
    Q_INVOKABLE void connectorAddClient(const QString &id, const QString &clientId, const QString &clientSecret);
    Q_INVOKABLE void connectorAddCustom(const QVariantMap &spec);
    Q_INVOKABLE void connectorSignIn(const QString &name);
    Q_INVOKABLE void connectorSignOut(const QString &name);
    Q_INVOKABLE void connectorSetToken(const QString &name, const QString &value);
    Q_INVOKABLE void connectorToggleTool(const QString &name, const QString &tool, bool enabled);
    Q_INVOKABLE void connectorImportScan();
    Q_INVOKABLE void connectorImport(const QStringList &keys);
    Q_INVOKABLE void skillsRefresh();
    Q_INVOKABLE void skillsToggle(const QString &name, bool enabled);
    Q_INVOKABLE void deleteProject(const QString &path);
    Q_INVOKABLE void browserNewTab(const QString &url = QString());
    Q_INVOKABLE void browserSwitchTab(const QString &id);
    Q_INVOKABLE void browserCloseTab(const QString &id);
    // width/height in CSS pixels; scale = devicePixelRatio x zoom, so frames match the screen.
    Q_INVOKABLE void browserResize(int width, int height, double scale = 1.0);
    Q_INVOKABLE void browserPoll();
    Q_INVOKABLE QString folderName(const QString &path) const;
    Q_INVOKABLE void focusDiff(const QString &path);
    Q_INVOKABLE void requestPanel(const QString &which);
    // Stop the agent process if it is still there and start a fresh one (the splash's Retry).
    Q_INVOKABLE void restartBridge();
    // Project picker: git repositories found on this machine (cached by the agent).
    Q_INVOKABLE void suggestProjects(bool refresh = false);
    // Make parent/name (optionally `git init` it) and open it as a project: projectFolderResult.
    Q_INVOKABLE void createProjectFolder(const QString &parent, const QString &name, bool gitInit);
    // git clone url into parent/name, then open it; progress in cloneState.
    Q_INVOKABLE void cloneProject(const QString &url, const QString &parent, const QString &name);
    Q_INVOKABLE void cancelClone();
    Q_INVOKABLE void resetClone();
    // Add a folder as a project and start a new chat in it (like choosing it in the folder dialog).
    Q_INVOKABLE void openProject(const QString &path);
    Q_INVOKABLE QString localPath(const QUrl &url) const;
    Q_INVOKABLE QUrl folderUrl(const QString &path) const;

signals:
    void accountChanged();
    void artChanged();
    void modelsChanged();
    void providersChanged();
    void settingsChanged();
    void uiChanged();
    void stringsChanged();
    void updateInfoChanged();
    void projectsChanged();
    void sessionsChanged();
    void undoChanged();
    void searchChanged();
    void activeSessionChanged();
    void diffsChanged();
    void attachmentsChanged();
    void runningChanged();
    void statusChanged();
    void noticeChanged();
    void approvalChanged();
    void remoteChanged();
    void planModeChanged();
    void pilotModeChanged();
    void personaChanged();
    // Pilot was asked to turn on and the usage warning should show first.
    void pilotUsageWarningRequested();
    void pilotEvent(const QVariantMap &event);
    // Voice control (voice.cpp): `voice` events from the backend and voice.* answers.
    void voiceEvent(const QVariantMap &event);
    // Spoken replies (speech.cpp): the reply on screen grew, finished, or Stop was pressed.
    void assistantStreamed();
    void assistantFinished(bool completed);
    void stopRequested();
    void bridgeErrorChanged();
    void startupChanged();
    void suggestionsChanged();
    void cloneStateChanged();
    void projectFolderResult(bool ok, const QString &pathOrError);
    void browserChanged();
    void browserActivity();
    void queueChanged();
    void agentsChanged();
    void terminalsChanged();
    void terminalOutput(const QString &id, const QString &text, bool error);
    void terminalDone(const QString &id, int code);
    void mcpChanged();
    // kind: auth (the browser opened for a sign-in), signedIn, error, done, imports.
    void connectorEvent(const QVariantMap &event);
    void skillsChanged();
    void browserImageChanged();
    void browserLoadChanged();
    void browserCursorChanged();
    void browserInstallsChanged();
    // Put text back in the message box (edit a sent or queued message).
    void composerFill(const QString &text);
    void diffFocus(const QString &path);
    void panelRequested(const QString &which);
    void authFinished(bool ok, const QString &message, bool needsSecondFactor);
    void turnsReloaded();
    void turnsModelChanged();
    void liveChatsChanged();
    void gitChanged();
    void gitBranchesChanged();
    void draftsChanged();
    void gitAccountsChanged();
    void gitRemoteAuthReady(const QString &project, const QVariantMap &info);
    void projectDetailsReady(const QString &project, const QVariantMap &details);
    void gitDiffReady(const QString &key, const QVariantList &files);
    void gitConflictReady(const QString &path, const QVariantMap &file);
    void gitMessage(const QString &text, bool error);

private:
    void startProcess();
    void loadDemo();
    QVariantList demoConnectors() const;
    void request(const QString &method, const QJsonObject &params, const QString &tag);
    void onReadyRead();
    void handleLine(const QByteArray &line);
    void handleEvent(const QJsonObject &obj);
    void handleResponse(const QString &tag, const QJsonObject &result);
    void applyAccount(const QJsonObject &result);
    void applyModels(const QJsonObject &result);
    void applySettings(const QJsonObject &result);
    void applyDictionary(const QJsonObject &result);
    void applyFrame(const QJsonObject &frame);
    void beginAssistantTurn();
    void setRunning(bool on);
    void setStatus(const QString &text);
    void setNotice(const QString &text);
    void updateTool(const QJsonObject &obj, TurnModel *model);
    // A chat that is running. The one on screen shares the visible state; the others keep
    // their own, so they carry on in the background (in any project) until you look again.
    struct LiveRun {
        QString runId;
        QString sessionId;
        QString project;
        TurnModel *model = nullptr;
        QVariantList diffs;
        QVariantList agents;
        QVariantMap approval;
        QVariantList queue;
        int rounds = 0;
        bool stopped = false;   // Stop was pressed: its late events are dropped
    };
    QHash<QString, LiveRun> m_runs;   // by run id
    QString m_viewRun;                // the run on screen, if it is running
    QSet<QString> m_unread;           // chats that finished while you were elsewhere
    void detachView();
    void attachRun(const QString &runId);
    void handleBackgroundEvent(LiveRun &run, const QString &event, const QJsonObject &obj);
    void finishRun(const QString &runId);
    QVariantMap m_git;
    // Drafts by key: a session id, or "draft:<uuid>" for a chat with no message yet.
    // Each is { text, project, updatedAt, createdAt }. Kept in ui.json as "drafts".
    QVariantMap m_drafts;
    QString m_draftKey;            // the "draft:" key of the new chat on screen, if any
    bool m_draftsLoaded = false;
    QTimer m_draftSave;
    QString currentDraftKey() const { return m_activeSession.isEmpty() ? m_draftKey : m_activeSession; }
    void leaveDraft();             // drop the new chat on screen if nothing was typed in it
    void saveDrafts();
    // The git operation in progress, kept apart so refreshes don't wipe it:
    // {action, index, label, startedAt}. While set, no other git action starts.
    QVariantMap m_gitBusy;
    QVariantList m_gitBranches;
    QVariantMap m_gitAccounts;
    void setGit(const QVariantMap &overview);
    QString findSerika() const;

    QProcess m_process;
    QByteArray m_buffer;
    int m_nextId = 1;
    QHash<int, QString> m_tags;
    bool m_demo = false;
    QVariantMap m_demoLive;           // sample data: chats shown as running or waiting

    bool m_signedIn = false;
    bool m_accountLoaded = false;
    QString m_username, m_email, m_plan, m_periodEnd, m_avatarUrl;
    QString m_sessionResetsAt, m_weeklyResetsAt;
    bool m_isPremium = false;
    double m_sessionPercent = 0;
    double m_weeklyPercent = 0;
    double m_sessionUsed = -1, m_sessionLimit = -1, m_weeklyUsed = -1, m_weeklyLimit = -1;
    QString m_artUrl, m_artArtist;

    QString m_selectedModel = QStringLiteral("openrouter/free");
    QVariantList m_freeModels, m_premiumModels, m_providers;
    bool m_providersLoading = false;

    QVariantMap m_settings, m_ui, m_updateInfo;
    QString m_locale = QStringLiteral("en");
    QString m_theme = QStringLiteral("dark");
    QString m_projectName, m_projectPath, m_version;
    QVariantMap m_strings;
    QVariantList m_locales;

    QVariantList m_projects;
    QVariantList m_sessions;
    void patchSession(const QString &id, const QString &key, const QVariant &value);
    // Offer to take an action back for a few seconds. `commit` runs when the time is up (or
    // another action replaces it, or the app quits); `undo` runs if you take it back.
    void offerUndo(const QString &text, std::function<void()> undo, std::function<void()> commit = {});
    void commitUndo();
    void deleteSessionNow(const QString &id);
    QString m_undoText;
    std::function<void()> m_undoAction;
    std::function<void()> m_undoCommit;
    QTimer m_undoTimer;
    QVariantMap m_searchHits;
    QString m_searchQuery;
    void markSeen(const QString &id);
    QString m_activeSession;
    TurnModel *m_view = new TurnModel(this);
    int m_assistantSerial = 0;
    QVariantList m_diffs;
    QVariantList m_attachments;
    QVariantList m_queue;
    QVariantList m_agents;   // sub-agents of the open chat, oldest first
    QVariantList m_terminals;               // {id, shell, cwd, running, exited}
    QHash<QString, QString> m_termText;     // output per terminal, capped
    QVariantMap m_mcp;
    QVariantList m_skills;
    QString m_browserImage;
    BrowserFrames *m_frames = new BrowserFrames;
    quint64 m_frameSerial = 0;
    void setBrowserFrame(const QString &base64);
    bool m_browserStreaming = false;
    int m_streamHolders = 0;                // panels that want the live picture
    // Tab actions go out one at a time, in order; polls sent before the latest action are dropped.
    QList<QPair<QString, QJsonObject>> m_browserQueue;
    bool m_browserInFlight = false;
    quint64 m_browserEpoch = 0;
    void browserAction(const QString &method, const QJsonObject &params);
    void browserNext();
    // Live frames are decoded on a worker thread; only the newest waiting frame is kept.
    QThreadPool m_decodePool;
    QByteArray m_pendingFrame;
    bool m_decoding = false;
    void queueFrame(const QByteArray &line);
    void decodeNext();
    // Mouse moves and wheel turns waiting for the next ~16 ms slot.
    QTimer m_moveTimer;
    QJsonObject m_pendingMove;
    QTimer m_wheelTimer;
    double m_wheelX = 0, m_wheelY = 0, m_wheelDx = 0, m_wheelDy = 0;
    int m_wheelModifiers = 0;
    bool m_cutPending = false;
    void flushMove();
    void flushWheel();
    void sendScaleHint();
    void applyLoad(bool loading, double progress);
    bool m_browserLoading = false;
    double m_browserProgress = 0;
    QString m_browserCursor;
    QVariantMap m_browserInstalls;
    bool m_folderMissing = false;
    QString m_folderMissingPath;
    bool m_projectsChecking = false;
    void applyProjects(const QJsonObject &result, bool manualCheck);
    void updateTerminal(const QString &id, const QVariantMap &changes);
    bool m_queuePaused = false;
    qint64 m_queueResumeAt = 0;
    QTimer m_queueTimer;
    QTimer m_modelsTimer;            // re-fetches the model list while the app is open
    qint64 m_modelsFetchedAt = 0;    // ms since epoch of the last request for a fresh list
    bool m_sendNowPending = false;
    QString m_turnAction;
    void startSend(const QString &prompt, const QVariantList &attachments);
    void dispatchQueue();
    void pauseQueue();
    int userIndexFor(int row) const;
    void turnRequest(const QString &method, int row, int offset, const QString &action);
    bool m_running = false;
    bool m_stopping = false;
    bool m_planMode = false;
    bool m_pilotMode = false;
    QVariantMap m_persona;
    int m_roundsSeen = 0;
    QString m_status, m_notice;
    QVariantMap m_approval;
    QVariantMap m_remote;
    // A chat started from serika.dev (remote sessions): shown live like one sent here.
    void adoptRemoteRun(const QJsonObject &obj);
    QString m_bridgeError;
    // Start-up progress (see startupStage).
    QString m_startupStage = QStringLiteral("bridge");
    QSet<QString> m_startupWaiting;
    bool m_workspaceReady = false;
    bool m_restarting = false;
    QTimer m_startupGrace;
    void noteLoaded(const QString &tag);
    void updateStartup();
    // Project picker
    QVariantList m_suggestions;
    bool m_suggestionsLoading = false;
    QVariantMap m_projectBranches;
    QVariantList m_scanRoots;
    QString m_defaultProjectParent;
    QVariantMap m_cloneState;   // {id, running, phase, percent, overall, line, error, path, done}
    QTimer *m_demoClone = nullptr;
    void setCloneState(const QVariantMap &changes);
    void handlePickerAnswer(const QString &tag, const QJsonObject &obj);
    void demoSuggestions();

    QVariantMap m_browser;
    bool m_browserBusy = false;
    QString m_browserError;
};
