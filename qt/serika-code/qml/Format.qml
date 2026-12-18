pragma Singleton
import QtQuick

QtObject {

    // Replace {token} placeholders in a translated string.
    function fmt(text, values) {
        var out = text || ""
        for (var key in values)
            out = out.split("{" + key + "}").join(values[key])
        return out
    }

    function str(strings, key) {
        return (strings && strings[key]) ? strings[key] : ""
    }

    // Look up a translated string: Format.t(ipc.strings, "NewChat", { n: 3 })
    function t(strings, key, values) {
        var text = strings ? strings[key] : undefined
        if (text === undefined) return ""
        return values ? fmt(text, values) : text
    }

    // Ask the art host for a size that fits the screen. It ignores parameters it does not know.
    function sizedArt(url, width, height) {
        if (!url) return ""
        return url + (url.indexOf("?") >= 0 ? "&" : "?") + "output=jpg&w=" + width + "&h=" + height + "&fit=cover&q=82"
    }

    // Today / Yesterday / Previous 7 days / Previous 30 days / month / year, newest first.
    function groupLabel(updatedAtSeconds, strings, nowMs) {
        var now = new Date(nowMs)
        var day = 86400000
        var start = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime()
        var ts = updatedAtSeconds * 1000
        if (ts >= start) return str(strings, "Today") || "Today"
        if (ts >= start - day) return str(strings, "Yesterday") || "Yesterday"
        if (ts >= start - 7 * day) return str(strings, "Previous7Days") || "Previous 7 days"
        if (ts >= start - 30 * day) return str(strings, "Previous30Days") || "Previous 30 days"
        var date = new Date(ts)
        if (date.getFullYear() === now.getFullYear())
            return date.toLocaleDateString(Qt.locale(), "MMMM")
        return String(date.getFullYear())
    }

    function groupSessions(sessions, query, strings) {
        var q = (query || "").trim().toLowerCase()
        var rows = []
        var list = (sessions || []).slice()
        list.sort(function (a, b) { return b.updatedAt - a.updatedAt })
        var now = Date.now()
        for (var i = 0; i < list.length; ++i) {
            var s = list[i]
            if (q && (s.title || "").toLowerCase().indexOf(q) < 0)
                continue
            rows.push({ id: s.id, title: s.title || "", group: groupLabel(s.updatedAt, strings, now) })
        }
        return rows
    }

    // "4h 57m", "3d 2h", "12m"
    function countdown(iso) {
        if (!iso) return ""
        var ms = new Date(iso).getTime() - Date.now()
        if (isNaN(ms)) return ""
        if (ms <= 0) return "0m"
        var s = Math.ceil(ms / 1000)
        var d = Math.floor(s / 86400)
        var h = Math.floor((s % 86400) / 3600)
        var m = Math.floor((s % 3600) / 60)
        if (d > 0) return d + "d " + h + "h"
        if (h > 0) return h + "h " + m + "m"
        return Math.max(1, m) + "m"
    }

    function expiry(iso) {
        if (!iso) return ""
        var date = new Date(iso)
        if (isNaN(date.getTime())) return ""
        return date.toLocaleDateString(Qt.locale(), "MMM d, yyyy")
    }

    function greetingKey(hour) {
        if (hour >= 5 && hour < 12) return "GoodMorning"
        if (hour >= 12 && hour < 18) return "GoodAfternoon"
        if (hour >= 18 && hour < 22) return "GoodEvening"
        return "GoodNight"
    }

    // Translated text when the dictionary has the key, otherwise the English fallback.
    function tr(strings, key, fallback, values) {
        var text = (strings && strings[key] !== undefined) ? strings[key] : fallback
        return values ? fmt(text, values) : text
    }

    // Percent without hiding small values: 0 -> "0", 0.16 -> "0.2", 0.04 -> "<0.1", 4.2 -> "4.2", 38.4 -> "38"
    function pct(p) {
        var n = Number(p)
        if (!isFinite(n) || n <= 0) return "0"
        if (n < 0.1) return "<0.1"
        if (n < 10) return (Math.round(n * 10) / 10).toString()
        return Math.round(n).toString()
    }

    // 1536 -> "1.5 KB"
    function bytes(n) {
        n = Number(n)
        if (!isFinite(n) || n <= 0) return "0 B"
        if (n < 1024) return n + " B"
        if (n < 1048576) return (n / 1024).toFixed(n < 10240 ? 1 : 0) + " KB"
        return (n / 1048576).toFixed(1) + " MB"
    }

    // 72022 -> "72K", 45000000 -> "45M"
    function compact(n) {
        n = Number(n)
        if (!isFinite(n) || n < 0) return ""
        if (n >= 1e9) return (n / 1e9).toFixed(n >= 1e10 ? 0 : 1).replace(/\.0$/, "") + "B"
        if (n >= 1e6) return (n / 1e6).toFixed(n >= 1e7 ? 0 : 1).replace(/\.0$/, "") + "M"
        if (n >= 1e3) return (n / 1e3).toFixed(n >= 1e4 ? 0 : 1).replace(/\.0$/, "") + "K"
        return Math.round(n).toString()
    }

    // "72K of 45M tokens"
    function tokens(used, limit) {
        if (used < 0 || limit <= 0) return ""
        return compact(used) + " of " + compact(limit) + " tokens"
    }

    // "now", "5m", "3h", "2d", "4w", "7mo"
    function relTime(seconds) {
        if (!seconds) return ""
        var diff = Math.max(0, Math.floor(Date.now() / 1000 - seconds))
        if (diff < 60) return "now"
        if (diff < 3600) return Math.floor(diff / 60) + "m"
        if (diff < 86400) return Math.floor(diff / 3600) + "h"
        if (diff < 86400 * 7) return Math.floor(diff / 86400) + "d"
        if (diff < 86400 * 30) return Math.floor(diff / (86400 * 7)) + "w"
        return Math.floor(diff / (86400 * 30)) + "mo"
    }

    // Same, from a unix time in the future: "in 3h 20m"
    function untilSeconds(seconds) {
        if (!seconds) return ""
        var diff = Math.floor(seconds - Date.now() / 1000)
        if (diff <= 0) return "now"
        var d = Math.floor(diff / 86400)
        var h = Math.floor((diff % 86400) / 3600)
        var m = Math.floor((diff % 3600) / 60)
        if (d > 0) return d + "d " + h + "h"
        if (h > 0) return h + "h " + m + "m"
        return Math.max(1, m) + "m"
    }

    function clockTime(seconds) {
        if (!seconds) return ""
        return new Date(seconds * 1000).toLocaleTimeString(Qt.locale(), "h:mm AP")
    }

    function shortPath(path) {
        var p = (path || "").replace(/\\/g, "/").replace(/^\/\/\?\//, "")
        var parts = p.split("/").filter(function (s) { return s.length > 0 })
        if (parts.length <= 2) return p
        return "…/" + parts.slice(-2).join("/")
    }

    function samePath(a, b) {
        return (a || "").replace(/\\/g, "/").toLowerCase() === (b || "").replace(/\\/g, "/").toLowerCase()
    }

    // Flat rows for the sidebar: a header per project, then its chats (newest first).
    // `collapsed` and `expanded` are maps keyed by project path; `live` maps session id to
    // "running", "waiting" or "done", so running chats always show and their project says so.
    // `sort`: "recent" (last activity, default), "created" (newest first) or "title" (A to Z).
    function chatOrder(sort, live, runningFirst) {
        return function (a, b) {
            if (runningFirst) {
                var ra = live[a.id] === "running" || live[a.id] === "waiting"
                var rb = live[b.id] === "running" || live[b.id] === "waiting"
                if (ra !== rb) return ra ? -1 : 1
            }
            if (sort === "title") return (a.title || "").localeCompare(b.title || "", undefined, { sensitivity: "base" })
            if (sort === "created") return (b.createdAt || b.updatedAt) - (a.createdAt || a.updatedAt)
            return b.updatedAt - a.updatedAt
        }
    }

    // Where a thread sits in the inbox (like T3 Code): "working" while it runs or waits for you,
    // "snoozed" until its wake time, "settled" once you have dealt with it, otherwise "active".
    // A thread that needs your approval always comes back, whatever its state.
    function threadState(s, live, now) {
        var l = live[s.id]
        if (l === "running" || l === "waiting") return "working"
        if (s.snoozedUntil && s.snoozedUntil > now) return "snoozed"
        if (s.settledAt) return "settled"
        return "active"
    }
    function nowSeconds() { return Math.floor(Date.now() / 1000) }

    // Snooze choices, each with its wake time (unix seconds): in 1 or 3 hours, this evening
    // (18:00, while it is still ahead), tomorrow 9:00, and next Monday 9:00.
    function snoozePresets() {
        var now = new Date()
        var at = function (d, h) { var x = new Date(d.getFullYear(), d.getMonth(), d.getDate(), h, 0, 0); return Math.floor(x.getTime() / 1000) }
        var out = [
            { label: "1 hour", until: Math.floor(now.getTime() / 1000) + 3600 },
            { label: "3 hours", until: Math.floor(now.getTime() / 1000) + 3 * 3600 }
        ]
        if (now.getHours() < 17) out.push({ label: "this evening", until: at(now, 18) })
        var tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1)
        out.push({ label: "tomorrow 9:00", until: at(tomorrow, 9) })
        var days = (8 - now.getDay()) % 7 || 7
        var monday = new Date(now.getFullYear(), now.getMonth(), now.getDate() + days)
        out.push({ label: "next week", until: at(monday, 9) })
        return out
    }

    // When a snoozed thread comes back: "14:30" today, "Tue 9:00" this week, else a date.
    function wakeLabel(seconds) {
        if (!seconds) return ""
        var d = new Date(seconds * 1000)
        var now = new Date()
        var time = d.toLocaleTimeString(Qt.locale(), "H:mm")
        if (d.toDateString() === now.toDateString()) return time
        if (d.getTime() - now.getTime() < 6 * 86400000) return d.toLocaleDateString(Qt.locale(), "ddd") + " " + time
        return d.toLocaleDateString(Qt.locale(), "d MMM") + " " + time
    }
    function threadRow(s, path, state, extra) {
        var row = { kind: "session", id: s.id, title: s.title || "", updatedAt: s.updatedAt, project: path,
                    state: state, pinned: !!s.pinnedAt, shared: s.shared === true, snoozedUntil: s.snoozedUntil || 0,
                    unread: (s.updatedAt || 0) > (s.seenAt || 0) + 1 && !s.draft }
        for (var k in extra) row[k] = extra[k]
        return row
    }
    function pinnedFirst(list) {
        return list.filter(function (s) { return !!s.pinnedAt }).sort(function (a, b) { return b.pinnedAt - a.pinnedAt })
                   .concat(list.filter(function (s) { return !s.pinnedAt }))
    }

    // A chat matches a search by its title or, through `hits` (id -> snippet from the agent), by
    // what was said in it.
    function matches(s, q, hits) {
        return !q || (s.title || "").toLowerCase().indexOf(q) >= 0 || (hits && hits[s.id] !== undefined)
    }

    // ---- Sidebar filters (the chips under the search) ----

    // A reply came in since you last had it open. Settled threads and new chats do not count.
    function isUnread(s) {
        return !s.draft && !s.settledAt && (s.updatedAt || 0) > (s.seenAt || 0) + 1
    }
    function isRunning(s, live) {
        return live[s.id] === "running" || live[s.id] === "waiting"
    }
    // "all", "unread", "running" or "pinned". `keepId` (the chat you have open) always passes, so
    // opening an unread chat does not pull it out from under you.
    function passesFilter(s, filter, live, keepId) {
        if (!filter || filter === "all") return true
        if (keepId && s.id === keepId) return true
        if (filter === "unread") return isUnread(s)
        if (filter === "running") return isRunning(s, live || {})
        if (filter === "pinned") return !!s.pinnedAt
        return true
    }
    function filterCounts(sessions, live) {
        live = live || {}
        var out = { all: 0, unread: 0, running: 0, pinned: 0 }
        var list = sessions || []
        for (var i = 0; i < list.length; ++i) {
            var s = list[i]
            if (s.draft) continue
            out.all++
            if (isUnread(s)) out.unread++
            if (isRunning(s, live)) out.running++
            if (s.pinnedAt) out.pinned++
        }
        return out
    }

    // ---- Sidebar: folder order ----

    function hasOrder(p) { return p.order !== undefined && p.order !== null && p.order > 0 }

    // Where a folder sits: pinned ones form a group on top. In each group the folders you never
    // placed by hand come first (a new folder shows on top; pinned ones in pin order, then the
    // one you are in, then by `sort`), then the ones you placed, by their rank. The agent sorts
    // its list the same way. `a`, `b`: { p: project, latest, created }.
    function folderCompare(a, b, sort) {
        if (!!a.p.pinned !== !!b.p.pinned) return a.p.pinned ? -1 : 1
        var ha = hasOrder(a.p), hb = hasOrder(b.p)
        if (ha !== hb) return ha ? 1 : -1
        if (ha && a.p.order !== b.p.order) return a.p.order - b.p.order
        if (a.p.pinned && (a.p.pinnedAt || 0) !== (b.p.pinnedAt || 0)) return (a.p.pinnedAt || 0) - (b.p.pinnedAt || 0)
        if (!!a.p.current !== !!b.p.current) return a.p.current ? -1 : 1
        if (sort === "title") return (a.p.name || "").localeCompare(b.p.name || "", undefined, { sensitivity: "base" })
        if (sort === "created") return (b.created || 0) - (a.created || 0)
        return (b.latest || 0) - (a.latest || 0)
    }

    // Dragging a folder: where it lands. `folders` is the live order, [{ path, pinned }], the
    // dragged one included. `y` is the centre of the dragged row in list coordinates, with the
    // list laid out as [Pinned section][pinned…][Folders section][the rest…] (`m`: rowH,
    // sectionH, spacing). The slot whose placeholder centre is nearest wins; a slot inside the
    // pinned group pins the folder, one below the Folders section unpins it.
    // Returns { folders, index, pinned }, or null when `dragPath` is not in the list.
    function folderDrop(folders, dragPath, y, m) {
        var dragged = null
        var pinned = [], rest = []
        for (var i = 0; i < folders.length; ++i) {
            var f = folders[i]
            if (f.path === dragPath) dragged = f
            else if (f.pinned) pinned.push(f)
            else rest.push(f)
        }
        if (!dragged) return null
        var spacing = m.spacing || 0
        var pitch = m.rowH + spacing
        var section = m.sectionH + spacing
        var best = null
        function consider(toPinned, k, top) {
            var d = Math.abs(top + m.rowH / 2 - y)
            if (best === null || d < best.d) best = { d: d, pinned: toPinned, k: k }
        }
        for (var k = 0; k <= pinned.length; ++k) consider(true, k, section + k * pitch)
        var base = section + pinned.length * pitch + section
        for (var j = 0; j <= rest.length; ++j) consider(false, j, base + j * pitch)
        var moved = {}
        for (var key in dragged) moved[key] = dragged[key]
        moved.pinned = best.pinned
        if (best.pinned) pinned.splice(best.k, 0, moved)
        else rest.splice(best.k, 0, moved)
        return { folders: pinned.concat(rest), index: best.pinned ? best.k : pinned.length + best.k, pinned: best.pinned }
    }

    // Top of a folder's row in the drag layout above (relative to the first row), or -1.
    function folderSlotTop(folders, path, m) {
        var spacing = m.spacing || 0
        var pitch = m.rowH + spacing
        var section = m.sectionH + spacing
        var pinned = 0, rest = 0
        for (var i = 0; i < folders.length; ++i) {
            var f = folders[i]
            if (f.path === path)
                return f.pinned ? section + pinned * pitch : section + countPinned(folders) * pitch + section + rest * pitch
            if (f.pinned) pinned++
            else rest++
        }
        return -1
    }
    function countPinned(folders) {
        var n = 0
        for (var i = 0; i < folders.length; ++i) if (folders[i].pinned) n++
        return n
    }

    // Move up / Move down (menu, Ctrl+↑/↓): one step within the folder's group (pinned or not).
    // Returns the new order, or null when it is already at that end of its group.
    function folderStep(folders, path, delta) {
        var i = -1
        for (var n = 0; n < folders.length; ++n) if (folders[n].path === path) { i = n; break }
        var j = i + delta
        if (i < 0 || j < 0 || j >= folders.length || !!folders[j].pinned !== !!folders[i].pinned) return null
        var out = folders.slice()
        out[i] = folders[j]
        out[j] = folders[i]
        return out
    }
    // Same order? (paths and pinned state)
    function sameFolders(a, b) {
        if (!a || !b || a.length !== b.length) return false
        for (var i = 0; i < a.length; ++i)
            if (a[i].path !== b[i].path || !!a[i].pinned !== !!b[i].pinned) return false
        return true
    }

    // Keyboard: the next row the cursor can land on from `index` (rows[index] may be missing),
    // skipping rows that only say something ("empty", "section").
    function focusableRow(r) { return r.kind !== "empty" && r.kind !== "section" }
    function stepRow(rows, index, delta) {
        var i = index
        for (var guard = 0; guard < rows.length; ++guard) {
            i += delta
            if (i < 0 || i >= rows.length) return index
            if (focusableRow(rows[i])) return i
        }
        return index
    }

    function projectRows(projects, sessions, query, collapsed, expanded, limit, live, sort, runningFirst, hits, opts) {
        live = live || {}
        opts = opts || {}
        var q = (query || "").trim().toLowerCase()
        var filter = opts.filter || "all"
        // A search or a filter shows every match, settled or snoozed, and hides empty folders.
        var narrow = q.length > 0 || filter !== "all"
        // While a folder is dragged: only folder rows, in the live order { order, path }.
        var drag = opts.drag || null
        var byProject = {}
        var list = (sessions || []).slice()
        list.sort(chatOrder(sort, live, runningFirst))
        for (var i = 0; i < list.length; ++i) {
            var s = list[i]
            if (!matches(s, q, hits) || !passesFilter(s, filter, live, opts.keepId)) continue
            var key = s.key || (s.project || "").replace(/\\/g, "/").toLowerCase()
            if (!byProject[key]) byProject[key] = []
            byProject[key].push(s)
        }
        var heads = (projects || []).map(function (p) {
            var key = p.key || (p.path || "").replace(/\\/g, "/").toLowerCase()
            var chats = byProject[key] || []
            var latest = chats.length ? chats[0].updatedAt : (p.lastUsed || 0)
            return { p: p, key: key, chats: chats, latest: latest }
        })
        // Chats from folders that are no longer in the project list still need a home.
        var known = {}
        heads.forEach(function (h) { known[h.key] = true })
        for (var key2 in byProject) {
            if (known[key2]) continue
            var first = byProject[key2][0]
            heads.push({ p: { path: first.project, name: first.project.replace(/\\/g, "/").split("/").pop(), exists: true,
                              sessionCount: byProject[key2].length, current: false },
                         key: key2, chats: byProject[key2], latest: first.updatedAt })
        }
        heads.forEach(function (h) {
            h.created = h.chats.reduce(function (m, s) { return Math.max(m, s.createdAt || s.updatedAt || 0) }, 0)
            h.latest = h.chats.reduce(function (m, s) { return Math.max(m, s.updatedAt || 0) }, h.latest)
        })
        if (drag) {
            var at = {}
            drag.order.forEach(function (f, n) { at[f.path] = { n: n, pinned: !!f.pinned } })
            heads.forEach(function (h) {
                var d = at[h.p.path]
                h.slot = d ? d.n : 1e6
                h.pinnedNow = d ? d.pinned : !!h.p.pinned
            })
            heads.sort(function (a, b) { return a.slot - b.slot })
        } else {
            heads.forEach(function (h) { h.pinnedNow = !!h.p.pinned })
            heads.sort(function (a, b) { return folderCompare(a, b, sort) })
        }
        var rows = []
        var now = nowSeconds()
        // "Pinned" and "Folders" headings once a folder is pinned, and always while one is dragged
        // (dropping between them pins or unpins it).
        var sections = !narrow && (drag !== null || heads.some(function (h) { return h.pinnedNow }))
        var restHeading = false
        if (sections)
            rows.push({ kind: "section", key: "pinned", empty: !heads.some(function (h) { return h.pinnedNow }), dragging: drag !== null })
        heads.forEach(function (h) {
            if (narrow && h.chats.length === 0) return
            if (sections && !h.pinnedNow && !restHeading) {
                restHeading = true
                rows.push({ kind: "section", key: "folders", empty: false, dragging: drag !== null })
            }
            var path = h.p.path
            var isCollapsed = drag !== null || (!narrow && collapsed && collapsed[path] === true)
            var running = h.chats.filter(function (s) { return live[s.id] === "running" || live[s.id] === "waiting" })
            // Settled and snoozed threads leave the list for their own shelves; a search finds them all.
            var open = [], settled = [], snoozed = []
            h.chats.forEach(function (s) {
                var st = threadState(s, live, now)
                if (!narrow && st === "settled") settled.push(s)
                else if (!narrow && st === "snoozed") snoozed.push(s)
                else open.push(s)
            })
            open = pinnedFirst(open)
            var exists = h.p.exists !== false
            rows.push({ kind: "project", path: path, name: h.p.name, exists: exists, current: h.p.current === true, scratch: h.p.scratch === true,
                        pinned: h.pinnedNow, alias: h.p.alias || "", folderName: h.p.folderName || h.p.name,
                        count: open.length, total: h.chats.length, collapsed: isCollapsed, running: running.length,
                        unread: open.filter(isUnread).length,
                        waiting: running.some(function (s) { return live[s.id] === "waiting" }),
                        placeholder: drag !== null && path === drag.path })
            if (isCollapsed) return
            // The folder is gone (unplugged drive, share down, moved): say so and offer the fixes.
            if (!exists)
                rows.push({ kind: "missing", path: path, scratch: h.p.scratch === true })
            var showAll = narrow || (expanded && expanded[path] === true)
            var shown = showAll ? open : open.slice(0, limit)
            // A running chat stays in view even when it is older than the ones shown.
            if (!showAll)
                running.forEach(function (s) { if (shown.indexOf(s) < 0) shown.push(s) })
            shown.forEach(function (s) {
                rows.push(threadRow(s, path, threadState(s, live, now), q && hits && hits[s.id] && (s.title || "").toLowerCase().indexOf(q) < 0 ? { snippet: hits[s.id] } : {}))
            })
            if (!showAll && open.length > limit)
                rows.push({ kind: "more", path: path, hidden: open.length - limit })
            else if (!narrow && showAll && open.length > limit)
                rows.push({ kind: "more", path: path, hidden: 0, less: true })
            if (h.chats.length === 0 && exists)
                rows.push({ kind: "empty", path: path })
            else if (h.chats.length > 0 && open.length === 0 && !narrow)
                rows.push({ kind: "empty", path: path, allSettled: true })
            if (snoozed.length > 0) {
                var snoozeOpen = expanded && expanded["snoozed:" + path] === true
                rows.push({ kind: "shelf", shelf: "snoozed", path: path, count: snoozed.length, open: snoozeOpen })
                if (snoozeOpen)
                    snoozed.sort(function (a, b) { return a.snoozedUntil - b.snoozedUntil })
                           .forEach(function (s) { rows.push(threadRow(s, path, "snoozed", {})) })
            }
            if (settled.length > 0) {
                var settledOpen = expanded && expanded["settled:" + path] === true
                rows.push({ kind: "shelf", shelf: "settled", path: path, count: settled.length, open: settledOpen })
                if (settledOpen)
                    settled.sort(function (a, b) { return b.settledAt - a.settledAt })
                           .forEach(function (s) { rows.push(threadRow(s, path, "settled", {})) })
            }
        })
        if (sections && !restHeading && drag !== null)
            rows.push({ kind: "section", key: "folders", empty: true, dragging: drag !== null })
        return rows
    }

    function ellipsize(text, max) {
        text = text || ""
        return text.length > max ? text.substring(0, max - 1) + "…" : text
    }

    // Which day bucket a time (unix seconds) falls in: today, yesterday, the last 7 or 30 days,
    // then one bucket per month.
    function dayBucket(seconds) {
        var now = new Date()
        var startToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime() / 1000
        var day = 86400
        if (seconds >= startToday) return { key: "0today", label: "Today" }
        if (seconds >= startToday - day) return { key: "1yesterday", label: "Yesterday" }
        if (seconds >= startToday - 7 * day) return { key: "2week", label: "Previous 7 days" }
        if (seconds >= startToday - 30 * day) return { key: "3month", label: "Previous 30 days" }
        var d = new Date(seconds * 1000)
        var months = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"]
        var month = 99 - d.getMonth()
        return { key: "4" + (9999 - d.getFullYear()) + (month < 10 ? "0" : "") + month, label: months[d.getMonth()] + " " + d.getFullYear() }
    }

    // Sidebar rows when chats are not grouped by project: by day ("date") or one list ("none").
    // Chats that are running can sit in their own group on top. Each chat carries its folder
    // name so you can tell projects apart.
    function chatRows(sessions, query, collapsed, live, group, sort, runningFirst, hits, opts) {
        live = live || {}
        opts = opts || {}
        var q = (query || "").trim().toLowerCase()
        var filter = opts.filter || "all"
        var narrow = q.length > 0 || filter !== "all"
        var list = (sessions || []).filter(function (s) { return matches(s, q, hits) && passesFilter(s, filter, live, opts.keepId) })
        list.sort(chatOrder(sort, live, false))
        var rows = []
        function folder(s) { return (s.project || "").replace(/\\/g, "/").replace(/\/$/, "").split("/").pop() }
        function push(key, label, chats) {
            if (chats.length === 0) return
            var isCollapsed = !narrow && collapsed && collapsed["group:" + key] === true
            var running = chats.filter(function (s) { return live[s.id] === "running" || live[s.id] === "waiting" })
            rows.push({ kind: "group", key: key, label: label, count: chats.length, collapsed: isCollapsed, running: running.length,
                        waiting: running.some(function (s) { return live[s.id] === "waiting" }) })
            if (isCollapsed) return
            chats.forEach(function (s) {
                var extra = { folder: folder(s), flat: true }
                if (q && hits && hits[s.id] && (s.title || "").toLowerCase().indexOf(q) < 0) extra.snippet = hits[s.id]
                rows.push(threadRow(s, s.project, threadState(s, live, nowSeconds()), extra))
            })
        }
        // Settled and snoozed threads go to their own groups at the end, closed until opened.
        var shelved = { settled: [], snoozed: [] }
        if (!narrow) {
            var nowFlat = nowSeconds()
            list = list.filter(function (s) {
                var st = threadState(s, live, nowFlat)
                if (st === "settled" || st === "snoozed") { shelved[st].push(s); return false }
                return true
            })
        }
        function pushShelf(key, label, chats) {
            if (chats.length === 0) return
            var closed = !(collapsed && collapsed["group:" + key] === false)
            rows.push({ kind: "group", key: key, label: label, count: chats.length, collapsed: closed, running: 0, waiting: false, shelf: true })
            if (closed) return
            chats.forEach(function (s) {
                rows.push(threadRow(s, s.project, key, { folder: folder(s), flat: true }))
            })
        }
        var pinned = list.filter(function (s) { return !!s.pinnedAt }).sort(function (a, b) { return b.pinnedAt - a.pinnedAt })
        push("pinned", "Pinned", pinned)
        list = list.filter(function (s) { return !s.pinnedAt })
        if (runningFirst) {
            var busy = list.filter(function (s) { return live[s.id] === "running" || live[s.id] === "waiting" })
            push("running", "Running now", busy)
            list = list.filter(function (s) { return busy.indexOf(s) < 0 })
        }
        if (group === "date") {
            var buckets = {}
            var order = []
            list.forEach(function (s) {
                var b = dayBucket(sort === "created" ? (s.createdAt || s.updatedAt) : s.updatedAt)
                if (!buckets[b.key]) { buckets[b.key] = { label: b.label, chats: [] }; order.push(b.key) }
                buckets[b.key].chats.push(s)
            })
            order.sort()
            order.forEach(function (k) { push(k, buckets[k].label, buckets[k].chats) })
        } else {
            push("all", sort === "title" ? "All chats, A to Z" : "All chats", list)
        }
        pushShelf("snoozed", "Snoozed", shelved.snoozed.sort(function (a, b) { return a.snoozedUntil - b.snoozedUntil }))
        pushShelf("settled", "Settled", shelved.settled.sort(function (a, b) { return b.settledAt - a.settledAt }))
        // Nothing at all: the sidebar shows its own empty state instead of a row.
        return rows
    }

    // Label, icon, and color for a tool call, for both Serika's tools and Claude Code / Codex tools.
    function toolMeta(name) {
        var n = (name || "")
        var lower = n.toLowerCase()
        if (lower === "delegate_task" || lower === "task" || lower === "agent") return { label: "Delegated", icon: "users", tint: "accent" }
        if (lower === "read_file" || lower === "read" || lower === "notebookread") return { label: "Read", icon: "file-text", tint: "info" }
        if (lower === "list_dir" || lower === "list_files" || lower === "ls") return { label: "Listed", icon: "folder", tint: "info" }
        if (lower === "search_text" || lower === "grep" || lower === "ripgrep") return { label: "Searched", icon: "search", tint: "accent" }
        if (lower === "search_files" || lower === "find_files" || lower === "glob") return { label: "Found files", icon: "search", tint: "accent" }
        if (lower === "write_file" || lower === "write") return { label: "Wrote", icon: "edit-2", tint: "success" }
        if (lower === "replace_in_file" || lower === "edit" || lower === "multiedit" || lower === "notebookedit") return { label: "Edited", icon: "edit-2", tint: "success" }
        if (lower === "apply_patch") return { label: "Applied patch", icon: "edit-2", tint: "success" }
        if (lower === "delete_file") return { label: "Deleted", icon: "trash-2", tint: "danger" }
        if (lower === "move_file") return { label: "Moved", icon: "arrow-right", tint: "success" }
        if (lower === "run_command" || lower === "bash" || lower === "powershell" || lower === "bashoutput") return { label: "Ran", icon: "terminal", tint: "warning" }
        if (lower === "command_output") return { label: "Checked", icon: "terminal", tint: "warning" }
        if (lower === "command_stop") return { label: "Stopped", icon: "terminal", tint: "warning" }
        if (lower === "git_status") return { label: "Git status", icon: "git-branch", tint: "warning" }
        if (lower === "git_diff") return { label: "Git diff", icon: "git-branch", tint: "warning" }
        if (lower === "git_log") return { label: "Git log", icon: "git-branch", tint: "warning" }
        if (lower === "git_commit") return { label: "Committed", icon: "git-branch", tint: "warning" }
        if (lower === "browser_open") return { label: "Opened", icon: "globe", tint: "info" }
        if (lower === "browser_snapshot") return { label: "Read page", icon: "eye", tint: "info" }
        if (lower === "browser_click") return { label: "Clicked", icon: "globe", tint: "info" }
        if (lower === "browser_type") return { label: "Typed", icon: "globe", tint: "info" }
        if (lower === "browser_press") return { label: "Pressed", icon: "globe", tint: "info" }
        if (lower === "browser_scroll") return { label: "Scrolled", icon: "globe", tint: "info" }
        if (lower === "browser_back") return { label: "Went back", icon: "globe", tint: "info" }
        if (lower === "webfetch") return { label: "Fetched", icon: "globe", tint: "info" }
        if (lower === "websearch" || lower === "web_search") return { label: "Searched the web", icon: "globe", tint: "info" }
        if (lower === "task" || lower === "agent") return { label: "Subagent", icon: "users", tint: "accent" }
        if (lower === "todowrite") return { label: "Updated tasks", icon: "check-square", tint: "accent" }
        if (lower.indexOf(".") > 0) return { label: n, icon: "tool", tint: "dim" }
        return { label: n, icon: "tool", tint: "dim" }
    }

    function tint(name) {
        if (name === "info") return Theme.info
        if (name === "accent") return Theme.accentSecondary
        if (name === "success") return Theme.success
        if (name === "warning") return Theme.warning
        if (name === "danger") return Theme.danger
        return Theme.textSecondary
    }

    function tintSoft(name) {
        var c = tint(name)
        return Qt.rgba(c.r, c.g, c.b, 0.14)
    }

    function steps(reasoning) {
        var lines = (reasoning || "").split("\n")
        var n = 0
        for (var i = 0; i < lines.length; ++i)
            if (lines[i].trim().length > 0) n++
        return Math.max(1, n)
    }

    function attr(source, name) {
        var match = new RegExp(name + "\\s*=\\s*\"([^\"]*)\"", "i").exec(source || "")
        return match ? match[1] : ""
    }

    // Website <artifact> tags become their own card. A half-written tag still
    // counts, so the card grows while the reply streams instead of dumping raw XML.
    function splitRich(md) {
        var blocks = []
        var text = md || ""
        var re = /<artifact\b([^>]*)>([\s\S]*?)(<\/artifact>|$)/gi
        var last = 0
        var match
        while ((match = re.exec(text)) !== null) {
            if (match.index > last)
                appendBlocks(blocks, text.substring(last, match.index))
            var body = match[2] || ""
            if (body.charAt(0) === "\n") body = body.substring(1)
            if (body.charAt(body.length - 1) === "\n") body = body.substring(0, body.length - 1)
            var kind = attr(match[1], "type") || "code"
            blocks.push({
                artifact: true,
                id: attr(match[1], "identifier"),
                kind: kind,
                title: attr(match[1], "title") || "Artifact",
                lang: attr(match[1], "language") || kind,
                closed: /<\/artifact>\s*$/i.test(match[0]),
                text: body
            })
            last = match.index + match[0].length
            if (match[0].length === 0) re.lastIndex++
        }
        if (last < text.length)
            appendBlocks(blocks, text.substring(last))
        return blocks
    }

    function appendBlocks(blocks, text) {
        var parts = splitBlocks(text)
        for (var i = 0; i < parts.length; ++i)
            blocks.push(parts[i])
    }

    // Split markdown into prose and fenced code so code gets its own card with a copy button.
    function splitBlocks(md) {
        var blocks = []
        var text = md || ""
        var re = /```([^\n`]*)\n([\s\S]*?)(```|$)/g
        var last = 0
        var match
        while ((match = re.exec(text)) !== null) {
            if (match.index > last) {
                var prose = text.substring(last, match.index)
                if (prose.trim().length > 0) blocks.push({ code: false, text: prose.trim() })
            }
            var body = match[2]
            if (body.charAt(body.length - 1) === "\n") body = body.substring(0, body.length - 1)
            blocks.push({ code: true, lang: match[1].trim(), text: body })
            last = match.index + match[0].length
            if (match[0].length === 0) re.lastIndex++
        }
        if (last < text.length) {
            var tail = text.substring(last)
            if (tail.trim().length > 0) blocks.push({ code: false, text: tail.trim() })
        }
        return blocks
    }

    function escapeHtml(s) {
        return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
    }

    // Prose Markdown (code fences are split off before) into blocks the chat draws itself:
    // heading, para, list, quote, callout, table, hr. Forgiving with half-streamed text.
    function mdBlocks(text) {
        var lines = (text || "").replace(/\r/g, "").split("\n")
        var out = []
        var listRe = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/
        var tableSep = /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{1,}:?\s*)*\|?\s*$/
        function isHeading(l) { return /^#{1,6}\s+\S/.test(l) }
        function isHr(l) { return /^\s*([-*_])(\s*\1){2,}\s*$/.test(l) }
        function isQuote(l) { return /^\s*>/.test(l) }
        function cells(l) {
            var s = l.trim()
            if (s.charAt(0) === "|") s = s.substring(1)
            if (s.charAt(s.length - 1) === "|") s = s.substring(0, s.length - 1)
            return s.replace(/\\\|/g, "\u0002").split("|").map(function (c) { return c.trim().replace(/\u0002/g, "|") })
        }
        var i = 0
        while (i < lines.length) {
            var line = lines[i]
            if (line.trim().length === 0) { i++; continue }
            var h = line.match(/^(#{1,6})\s+(.*?)\s*#*\s*$/)
            if (h) { out.push({ type: "heading", level: h[1].length, text: h[2] }); i++; continue }
            if (isHr(line)) { out.push({ type: "hr" }); i++; continue }
            // Table: a header row, then a separator row
            if (line.indexOf("|") >= 0 && i + 1 < lines.length && tableSep.test(lines[i + 1])) {
                var header = cells(line)
                var align = cells(lines[i + 1]).map(function (c) {
                    var l = c.charAt(0) === ":", r = c.charAt(c.length - 1) === ":"
                    return l && r ? "center" : (r ? "right" : "left")
                })
                var rows = []
                i += 2
                while (i < lines.length && lines[i].indexOf("|") >= 0 && lines[i].trim().length > 0) {
                    var row = cells(lines[i])
                    while (row.length < header.length) row.push("")
                    rows.push(row.slice(0, header.length))
                    i++
                }
                out.push({ type: "table", header: header, align: align, rows: rows })
                continue
            }
            if (isQuote(line)) {
                var quoted = []
                while (i < lines.length && isQuote(lines[i])) {
                    quoted.push(lines[i].replace(/^\s*>\s?/, ""))
                    i++
                }
                var callout = (quoted[0] || "").match(/^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\s*(.*)$/i)
                if (callout) {
                    var rest = quoted.slice(1)
                    if (callout[2].trim().length > 0) rest.unshift(callout[2])
                    out.push({ type: "callout", kind: callout[1].toLowerCase(), text: rest.join("\n").trim() })
                } else {
                    out.push({ type: "quote", text: quoted.join("\n").trim() })
                }
                continue
            }
            if (listRe.test(line)) {
                var items = []
                var base = line.match(listRe)[1].length
                while (i < lines.length) {
                    var l2 = lines[i]
                    var m = l2.match(listRe)
                    if (m) {
                        var indent = Math.max(0, m[1].replace(/\t/g, "    ").length - base)
                        var body = m[3]
                        var task = body.match(/^\[([ xX])\]\s+(.*)$/)
                        // A top-level item of another kind (bullets after numbers, tasks) starts a new list.
                        if (indent < 2 && items.length > 0) {
                            var first = items[0]
                            var kind = task ? "task" : (/\d/.test(m[2]) ? "ordered" : "bullet")
                            var firstKind = first.checked !== null ? "task" : (first.ordered ? "ordered" : "bullet")
                            if (kind !== firstKind) break
                        }
                        items.push({
                            depth: Math.min(4, Math.floor(indent / 2)),
                            ordered: /\d/.test(m[2]),
                            num: /\d/.test(m[2]) ? parseInt(m[2]) : 0,
                            checked: task ? (task[1] !== " ") : null,
                            text: task ? task[2] : body
                        })
                        i++
                    } else if (l2.trim().length > 0 && /^\s{2,}/.test(l2) && items.length > 0) {
                        items[items.length - 1].text += "\n" + l2.trim()   // continuation line
                        i++
                    } else if (l2.trim().length === 0 && i + 1 < lines.length && listRe.test(lines[i + 1])) {
                        i++                                              // loose list: blank between items
                    } else {
                        break
                    }
                }
                out.push({ type: "list", items: items })
                continue
            }
            var para = []
            while (i < lines.length && lines[i].trim().length > 0 && !isHeading(lines[i]) && !isHr(lines[i])
                   && !isQuote(lines[i]) && !listRe.test(lines[i])
                   && !(lines[i].indexOf("|") >= 0 && i + 1 < lines.length && tableSep.test(lines[i + 1]))) {
                para.push(lines[i])
                i++
            }
            if (para.length === 0) { para.push(lines[i]); i++ }
            out.push({ type: "para", text: para.join("\n") })
        }
        return out
    }

    // Inline Markdown to Qt rich text: `code` as a tinted chip, links, bold, italic,
    // strikethrough, and line breaks. `c` holds colors: { code, codeText, link }.
    function mdInline(src, c) {
        var keep = []
        function hold(html) { keep.push(html); return "\u0001" + (keep.length - 1) + "\u0001" }
        var s = (src || "").replace(/`([^`\n]+)`/g, function (m, code) {
            // Thin no-break spaces pad the tint without a full gap before punctuation.
            return hold("<span style=\"font-family:'" + c.mono + "';background-color:" + c.code + ";color:" + c.codeText + ";\"> "
                        + escapeHtml(code) + " </span>")
        })
        s = s.replace(/!\[([^\]]*)\]\(([^)\s]+)[^)]*\)/g, function (m, alt, url) {
            return hold("<a href=\"" + escapeHtml(url) + "\" style=\"color:" + c.link + ";text-decoration:none;\">🖼 " + escapeHtml(alt || url) + "</a>")
        })
        s = s.replace(/\[([^\]]+)\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g, function (m, label, url) {
            return hold("<a href=\"" + escapeHtml(url) + "\" style=\"color:" + c.link + ";text-decoration:none;\">" + mdEmphasis(escapeHtml(label)) + "</a>")
        })
        s = s.replace(/(^|[\s(])(https?:\/\/[^\s<>()]+[^\s<>().,;:!?'"])/g, function (m, pre, url) {
            return pre + hold("<a href=\"" + escapeHtml(url) + "\" style=\"color:" + c.link + ";text-decoration:none;\">" + escapeHtml(url) + "</a>")
        })
        s = mdEmphasis(escapeHtml(s))
        s = s.replace(/\n/g, "<br/>")
        return s.replace(/\u0001(\d+)\u0001/g, function (m, n) { return keep[parseInt(n)] })
    }

    function mdEmphasis(s) {
        return s.replace(/\*\*\*(?!\s)([^*]+?)\*\*\*/g, "<b><i>$1</i></b>")
                .replace(/\*\*(?!\s)(.+?)\*\*/g, "<b>$1</b>")
                .replace(/(^|[^\w])__(?!\s)(.+?)__(?!\w)/g, "$1<b>$2</b>")
                .replace(/(^|[^*\w])\*(?![\s*])([^*\n]+?)\*(?!\*)/g, "$1<i>$2</i>")
                .replace(/(^|[^\w])_(?![\s_])([^_\n]+?)_(?!\w)/g, "$1<i>$2</i>")
                .replace(/~~(?!\s)(.+?)~~/g, "<s>$1</s>")
    }

    function diffHtml(diff, light, mono) {
        var lines = (diff || "").split("\n")
        var out = ""
        for (var i = 0; i < lines.length; ++i) {
            var line = lines[i]
            var color = light ? "#3f3f46" : "#a1a1aa"
            var bg = "transparent"
            if (line.indexOf("@@") === 0) { color = "#a78bfa"; bg = light ? "#1a8b5cf6" : "#148b5cf6" }
            else if (line.charAt(0) === "+") { color = light ? "#047857" : "#6ee7b7"; bg = light ? "#1a10b981" : "#1410b981" }
            else if (line.charAt(0) === "-") { color = light ? "#be123c" : "#fda4af"; bg = light ? "#1af43f5e" : "#14f43f5e" }
            out += "<div style=\"color:" + color + ";background-color:" + bg + ";white-space:pre;\">" +
                   (escapeHtml(line) || "&nbsp;") + "</div>"
        }
        return "<div style=\"font-family:'" + mono + "';font-size:12px;\">" + out + "</div>"
    }

    // The limit in force now for a subscription provider, or null. A window counts while the
    // provider rejected it and its reset is still ahead, so a stale "limited" flag clears itself.
    function providerLimit(provider, nowMs) {
        var usage = provider && provider.usage ? provider.usage : null
        if (!usage) return null
        var now = (nowMs || Date.now()) / 1000
        var windows = usage.windows || []
        var found = null
        for (var i = 0; i < windows.length; ++i) {
            var w = windows[i]
            var reset = Number(w.resets_at || 0)
            var over = w.status === "rejected" || Number(w.used) >= 1
            if (over && (reset === 0 || reset > now) && (!found || reset > found.resetsAt))
                found = { name: provider.name || "", label: w.label || w.key || "", resetsAt: reset }
        }
        if (!found && usage.limited === true && windows.length === 0 && now - Number(usage.updated_at || 0) < 5 * 3600)
            found = { name: provider.name || "", label: "", resetsAt: 0 }
        return found
    }

    // Serika's own allowance: the weekly or the session window is used up.
    function serikaLimit(weeklyPercent, weeklyResetsAt, sessionPercent, sessionResetsAt) {
        if (weeklyPercent >= 100)
            return { name: "Serika", label: "Weekly", resetsAt: weeklyResetsAt ? new Date(weeklyResetsAt).getTime() / 1000 : 0 }
        if (sessionPercent >= 100)
            return { name: "Serika", label: "Session", resetsAt: sessionResetsAt ? new Date(sessionResetsAt).getTime() / 1000 : 0 }
        return null
    }

    // "Claude Code · Weekly limit reached. Resets in 3d 2h."
    function limitText(limit, strings) {
        if (!limit) return ""
        var what = limit.label ? limit.label + " " + (tr(strings, "LimitWord", "limit")) : tr(strings, "UsageLimit", "Usage limit")
        var text = (limit.name ? limit.name + " · " : "") + what + " " + tr(strings, "ReachedWord", "reached") + "."
        if (limit.resetsAt > 0) {
            var reset = tr(strings, "ResetsIn", "resets in {n}", { n: countdown(new Date(limit.resetsAt * 1000).toISOString()) })
            text += " " + reset.charAt(0).toUpperCase() + reset.substring(1) + "."
        }
        return text
    }

    // Unified diff → rows for the Changes pane: { kind: hunk|add|del|ctx, old, new, text }.
    function diffLines(diff) {
        var out = []
        var lines = (diff || "").split("\n")
        var oldNo = 0, newNo = 0
        var header = false   // git's per-file header (mode, rename, index lines) up to the first hunk
        for (var i = 0; i < lines.length; ++i) {
            var line = lines[i]
            if (line.indexOf("diff --git") === 0) { header = true; continue }
            if (line.indexOf("+++") === 0 || line.indexOf("---") === 0 || line.indexOf("index ") === 0)
                continue
            if (header && line.indexOf("@@") !== 0) continue
            if (line.indexOf("@@") === 0) {
                header = false
                var m = line.match(/@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@(.*)/)
                if (m) { oldNo = parseInt(m[1]); newNo = parseInt(m[2]) }
                out.push({ kind: "hunk", old: "", new: "", text: m && m[3] ? m[3].trim() : "" })
                continue
            }
            if (line.length === 0 && i === lines.length - 1) continue
            var c = line.charAt(0)
            if (c === "+") { out.push({ kind: "add", old: "", new: String(newNo++), text: line.substring(1) }) }
            else if (c === "-") { out.push({ kind: "del", old: String(oldNo++), new: "", text: line.substring(1) }) }
            else if (c === "\\") { continue }
            else { out.push({ kind: "ctx", old: String(oldNo++), new: String(newNo++), text: line.substring(1) }) }
        }
        return out
    }

    function diffStats(diff) {
        var add = 0, del = 0
        var lines = (diff || "").split("\n")
        for (var i = 0; i < lines.length; ++i) {
            var c = lines[i].charAt(0)
            if (c === "+" && lines[i].indexOf("+++") !== 0) add++
            else if (c === "-" && lines[i].indexOf("---") !== 0) del++
        }
        return { add: add, del: del }
    }
}