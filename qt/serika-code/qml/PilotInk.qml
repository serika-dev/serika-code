import QtQuick
import QtQuick.Shapes

// One annotation Serika Pilot draws on the screen (overlay_show), like a person with a marker:
// strokes draw themselves in with a slight hand-drawn wobble ("sketch", the default) or as
// precise shapes ("clean"). Everything is a function of the overlay's clock (`now`) and the
// item's start time (`t0`), so an item looks the same however often it is recreated (when more
// are appended) and the screenshot harness can render any moment.
Item {
    id: ink
    required property var modelData
    property real stageW: 1
    property real stageH: 1
    property double now: 0
    // Only the latest spotlight and laser pointer that have started show.
    property int activeSpot: -1
    property int activePointer: -1

    readonly property var d: modelData
    readonly property string kind: d.type || ""
    readonly property bool sketch: (d.style || "sketch") !== "clean"
    readonly property int seed: d.serial || 1
    readonly property color tint: tone(d.color)
    readonly property double age: now - (d.t0 || 0)
    readonly property bool lineKind: ["circle", "box", "arrow", "underline", "check", "cross", "pen", "spotlight"].indexOf(kind) >= 0
    readonly property var geo: build(stageW, stageH, d)
    readonly property real drawMs: {
        const len = geo.total
        switch (kind) {
        case "circle": return 560
        case "box": return 700
        case "arrow": return clamp(len * 1.0, 300, 650)
        case "underline": return clamp(len * 0.8, 240, 550)
        case "check": return 300
        case "cross": return 420
        case "pen": return clamp(len * 1.1, 300, 1600)
        case "marker": return clamp(geo.lines * 320, 320, 1300)
        case "spotlight": return 520
        case "step": return 320
        case "pointer": return Math.max(1, d.moveMs || 0)
        default: return 260
        }
    }
    readonly property real raw: clamp(age / drawMs, 0, 1)
    readonly property real progress: sketch ? easeInOutSine(raw) : easeOutCubic(raw)
    // Labels fade in as the stroke finishes.
    readonly property real labelIn: clamp((age - drawMs * 0.7) / 220, 0, 1)
    readonly property real weight: kind === "pen" ? (d.thickness || 5) : sketch ? 5 : 4
    readonly property var vis: visibleStrokes(progress, 0, 0)

    anchors.fill: parent
    visible: age >= 0 && (kind !== "spotlight" || activeSpot === seed) && (kind !== "pointer" || activePointer === seed)
    z: kind === "spotlight" ? 0 : kind === "marker" ? 1 : kind === "text" || kind === "step" ? 3 : kind === "pointer" ? 4 : 2

    function tone(name) {
        if (name === "red") return "#f43f5e"
        if (name === "green") return "#22c55e"
        if (name === "yellow") return "#facc15"
        if (name === "blue") return "#3b82f6"
        if (name === "orange") return "#f97316"
        if (name === "pink") return "#ec4899"
        if (name === "white") return "#ffffff"
        return "#8b5cf6"
    }
    function clamp(v, lo, hi) { return Math.max(lo, Math.min(hi, v)) }
    function easeInOutSine(t) { return -(Math.cos(Math.PI * t) - 1) / 2 }
    function easeOutCubic(t) { return 1 - Math.pow(1 - t, 3) }
    function easeOutBack(t) { const c = 1.7; return 1 + (c + 1) * Math.pow(t - 1, 3) + c * Math.pow(t - 1, 2) }
    function easeInOutCubic(t) { return t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2 }
    // Deterministic noise from the item's serial: the same wobble every time it is drawn.
    function rnd(i) { const v = Math.sin(seed * 91.173 + i * 12.9898) * 43758.5453; return v - Math.floor(v) }
    function jit(i, amp) { return sketch ? (rnd(i) - 0.5) * 2 * amp : 0 }

    function stroke(pts) {
        const cum = [0]
        for (let i = 1; i < pts.length; ++i)
            cum.push(cum[i - 1] + Math.hypot(pts[i][0] - pts[i - 1][0], pts[i][1] - pts[i - 1][1]))
        return { pts: pts, cum: cum, len: cum[cum.length - 1] }
    }
    // A slightly uneven loop that overshoots its start, as a hand draws a circle.
    function ellipse(cx, cy, rx, ry, salt) {
        const pts = []
        const a0 = sketch ? -2.35 + rnd(salt + 1) * 0.7 : -Math.PI / 2
        const sweep = sketch ? Math.PI * 2 + 0.35 + rnd(salt + 2) * 0.35 : Math.PI * 2
        const tilt = jit(salt + 3, 0.07)
        const ph = rnd(salt + 4) * 6.28
        const c = Math.cos(tilt), s = Math.sin(tilt)
        const n = 72
        for (let i = 0; i <= n; ++i) {
            const t = i / n, a = a0 + sweep * t
            const f = sketch ? 1.08 * (1 + 0.03 * Math.sin(a * 2 + ph)) * (1 + 0.07 * (t - 0.5)) : 1
            const x = rx * f * Math.cos(a), y = ry * f * Math.sin(a)
            pts.push([cx + x * c - y * s, cy + x * s + y * c])
        }
        return pts
    }
    // Corners joined by slightly wavy edges; the sketch closes a little past its start.
    function rectPath(x, y, w, h, salt) {
        if (!sketch)
            return [[x, y], [x + w, y], [x + w, y + h], [x, y + h], [x, y]]
        const k = [[x + jit(salt, 3), y + jit(salt + 1, 3)], [x + w + jit(salt + 2, 3), y + jit(salt + 3, 3)],
                   [x + w + jit(salt + 4, 3), y + h + jit(salt + 5, 3)], [x + jit(salt + 6, 3), y + h + jit(salt + 7, 3)]]
        const corners = [k[0], k[1], k[2], k[3], k[0], [k[0][0] + Math.min(w * 0.12, 24), k[0][1] + jit(salt + 8, 2)]]
        const pts = [corners[0]]
        for (let e = 1; e < corners.length; ++e) {
            const a = corners[e - 1], b = corners[e]
            const len = Math.hypot(b[0] - a[0], b[1] - a[1]) || 1
            const nx = -(b[1] - a[1]) / len, ny = (b[0] - a[0]) / len
            const bow = jit(salt + 10 + e, 2.2)
            for (let i = 1; i <= 8; ++i) {
                const t = i / 8, sw = Math.sin(Math.PI * t) * bow
                pts.push([a[0] + (b[0] - a[0]) * t + nx * sw, a[1] + (b[1] - a[1]) * t + ny * sw])
            }
        }
        return pts
    }
    function wobbleLine(a, b, salt, amp) {
        const pts = []
        const ph = rnd(salt) * 6.28
        const len = Math.hypot(b[0] - a[0], b[1] - a[1]) || 1
        const nx = -(b[1] - a[1]) / len, ny = (b[0] - a[0]) / len
        const n = Math.max(2, Math.min(24, Math.round(len / 12)))
        for (let i = 0; i <= n; ++i) {
            const t = i / n
            const w = sketch ? amp * Math.sin(t * Math.PI * 2 + ph) * Math.sin(t * Math.PI) : 0
            pts.push([a[0] + (b[0] - a[0]) * t + nx * w, a[1] + (b[1] - a[1]) * t + ny * w])
        }
        return pts
    }
    // Catmull-Rom through the model's points, so a freehand stroke is smooth.
    function smooth(p, closed) {
        if (p.length < 3)
            return p
        const src = closed ? p.concat([p[0]]) : p
        const at = i => closed ? src[(i + src.length - 1) % (src.length - 1)] : src[Math.max(0, Math.min(src.length - 1, i))]
        const out = [src[0]]
        for (let i = 0; i < src.length - 1; ++i) {
            const p0 = at(i - 1), p1 = src[i], p2 = src[i + 1], p3 = at(i + 2)
            for (let k = 1; k <= 6; ++k) {
                const t = k / 6, t2 = t * t, t3 = t2 * t
                out.push([0.5 * (2 * p1[0] + (-p0[0] + p2[0]) * t + (2 * p0[0] - 5 * p1[0] + 4 * p2[0] - p3[0]) * t2 + (-p0[0] + 3 * p1[0] - 3 * p2[0] + p3[0]) * t3),
                          0.5 * (2 * p1[1] + (-p0[1] + p2[1]) * t + (2 * p0[1] - 5 * p1[1] + 4 * p2[1] - p3[1]) * t2 + (-p0[1] + 3 * p1[1] - 3 * p2[1] + p3[1]) * t3)])
            }
        }
        return out
    }

    // The strokes of this item in stage pixels, drawn one after the other.
    function build(W, H, item) {
        const list = []
        const result = { list: list, total: 1, lines: 1, box: Qt.rect(0, 0, 0, 0) }
        if (W <= 1 || !item)
            return result
        const P = p => [p[0] * W, p[1] * H]
        switch (item.type) {
        case "circle": {
            const r = item.r || 0.02
            list.push(stroke(ellipse(item.x * W, item.y * H, Math.max(10, (item.rx || r) * W), Math.max(10, (item.ry || r) * W), 0)))
            break
        }
        case "box":
            list.push(stroke(rectPath(item.x * W, item.y * H, item.w * W, item.h * H, 0)))
            break
        case "spotlight":
            if (item.shape === "circle") {
                const r = Math.max(12, (item.r || 0.05) * W)
                list.push(stroke(ellipse(item.x * W, item.y * H, r, r, 0)))
            } else {
                list.push(stroke(rectPath(item.x * W - 6, item.y * H - 6, item.w * W + 12, item.h * H + 12, 0)))
            }
            break
        case "arrow": {
            const ax = item.x1 * W, ay = item.y1 * H, bx = item.x2 * W, by = item.y2 * H
            const len = Math.max(1, Math.hypot(bx - ax, by - ay))
            const nx = -(by - ay) / len, ny = (bx - ax) / len
            const bend = ((item.curve || 0) * 0.5 + jit(1, 0.06)) * len
            const cx = (ax + bx) / 2 + nx * bend, cy = (ay + by) / 2 + ny * bend
            const shaft = []
            for (let i = 0; i <= 28; ++i) {
                const t = i / 28, u = 1 - t
                shaft.push([u * u * ax + 2 * u * t * cx + t * t * bx, u * u * ay + 2 * u * t * cy + t * t * by])
            }
            list.push(stroke(shaft))
            let dx = bx - cx, dy = by - cy
            const dl = Math.max(1e-6, Math.hypot(dx, dy))
            dx /= dl; dy /= dl
            const hl = clamp(len * 0.2, 12, 24)
            const wing = a => [bx - (dx * Math.cos(a) - dy * Math.sin(a)) * hl, by - (dx * Math.sin(a) + dy * Math.cos(a)) * hl]
            const w1 = wing(0.5 + jit(2, 0.08)), w2 = wing(-0.5 + jit(3, 0.08))
            list.push(stroke([w1, [bx, by], w2]))
            break
        }
        case "underline":
            list.push(stroke(wobbleLine([item.x1 * W, item.y1 * H], [item.x2 * W, item.y2 * H + jit(1, 2)], 2, 1.6)))
            break
        case "check": {
            const S = Math.max(10, (item.s || 0.02) * W), x = item.x * W, y = item.y * H
            list.push(stroke([[x - 0.5 * S + jit(1, 2), y - 0.02 * S], [x - 0.12 * S, y + 0.42 * S + jit(2, 2)], [x + 0.55 * S + jit(3, 3), y - 0.52 * S]]))
            break
        }
        case "cross": {
            const S = Math.max(10, (item.s || 0.02) * W), x = item.x * W, y = item.y * H, h = 0.45 * S
            list.push(stroke(wobbleLine([x - h + jit(1, 2), y - h], [x + h, y + h + jit(2, 2)], 3, 1)))
            list.push(stroke(wobbleLine([x + h + jit(4, 2), y - h], [x - h, y + h + jit(5, 2)], 6, 1)))
            break
        }
        case "pen": {
            const pts = (item.points || []).map(P)
            list.push(stroke(smooth(pts, !!item.closed)))
            break
        }
        case "marker": {
            // Back-and-forth swipes of a highlighter, one per text line.
            const x = item.x * W, y = item.y * H, w = item.w * W, h = item.h * H
            const lines = Math.max(1, Math.round(h / 30))
            const th = h / lines * 1.15
            const inset = Math.min(th * 0.35, w / 4)
            const pts = []
            for (let i = 0; i < lines; ++i) {
                const yy = y + (i + 0.5) * h / lines
                const left = [x + inset + jit(10 + i, 2), yy + jit(20 + i, 1.5)]
                const right = [x + w - inset + jit(30 + i, 3), yy + jit(40 + i, 1.5)]
                const seg = i % 2 === 0 ? wobbleLine(left, right, 50 + i, 0.8) : wobbleLine(right, left, 50 + i, 0.8)
                for (const p of seg)
                    pts.push(p)
            }
            list.push(stroke(pts))
            result.lines = lines
            result.thickness = th
            result.box = Qt.rect(x - th, y - th, w + 2 * th, h + 2 * th)
            break
        }
        case "pointer":
            list.push(stroke((item.points || []).map(P)))
            break
        }
        let total = 0
        for (const s of list)
            total += s.len
        result.total = Math.max(1, total)
        return result
    }

    function upto(st, L, ox, oy) {
        const out = []
        const p = st.pts, c = st.cum
        if (L <= 0 || p.length < 2)
            return out
        out.push(Qt.point(p[0][0] - ox, p[0][1] - oy))
        for (let i = 1; i < p.length; ++i) {
            if (c[i] <= L) {
                out.push(Qt.point(p[i][0] - ox, p[i][1] - oy))
            } else {
                const f = (L - c[i - 1]) / Math.max(1e-6, c[i] - c[i - 1])
                out.push(Qt.point(p[i - 1][0] + (p[i][0] - p[i - 1][0]) * f - ox, p[i - 1][1] + (p[i][1] - p[i - 1][1]) * f - oy))
                break
            }
        }
        return out
    }
    function visibleStrokes(prog, ox, oy) {
        let L = prog * geo.total
        const res = []
        for (const st of geo.list) {
            res.push(upto(st, L, ox, oy))
            L -= st.len
        }
        return res
    }
    function pointAt(L) {
        const st = geo.list[0]
        if (!st || st.pts.length === 0)
            return Qt.point(0, 0)
        const p = st.pts, c = st.cum
        if (L <= 0 || p.length === 1)
            return Qt.point(p[0][0], p[0][1])
        for (let i = 1; i < p.length; ++i) {
            if (c[i] >= L) {
                const f = (L - c[i - 1]) / Math.max(1e-6, c[i] - c[i - 1])
                return Qt.point(p[i - 1][0] + (p[i][0] - p[i - 1][0]) * f, p[i - 1][1] + (p[i][1] - p[i - 1][1]) * f)
            }
        }
        return Qt.point(p[p.length - 1][0], p[p.length - 1][1])
    }
    // Where the laser dot is `back` ms ago.
    function pointerAt(back) {
        const st = geo.list[0]
        const t = clamp((age - back) / drawMs, 0, 1)
        return pointAt(easeInOutCubic(t) * (st ? st.len : 0))
    }
    function keepX(x, w) { return clamp(x, 8, stageW - w - 8) }
    function keepY(y, h) { return clamp(y, 8, stageH - h - 8) }

    // ---- Spotlight: everything but the hole is dimmed -------------------------------------
    Shape {
        anchors.fill: parent
        visible: ink.kind === "spotlight"
        preferredRendererType: Shape.CurveRenderer
        opacity: ink.clamp(ink.age / 420, 0, 1)
        ShapePath {
            strokeColor: "transparent"
            fillColor: Qt.rgba(0.02, 0.01, 0.06, 0.55)
            fillRule: ShapePath.OddEvenFill
            PathSvg {
                path: {
                    const W = ink.stageW, H = ink.stageH, d = ink.d
                    if (ink.kind !== "spotlight")
                        return ""
                    const outer = "M 0 0 L " + W + " 0 L " + W + " " + H + " L 0 " + H + " Z "
                    if (d.shape === "circle") {
                        const r = Math.max(12, (d.r || 0.05) * W) + 4, cx = d.x * W, cy = d.y * H
                        return outer + "M " + (cx + r) + " " + cy + " A " + r + " " + r + " 0 1 0 " + (cx - r) + " " + cy
                               + " A " + r + " " + r + " 0 1 0 " + (cx + r) + " " + cy + " Z"
                    }
                    const x = d.x * W - 8, y = d.y * H - 8, w = d.w * W + 16, h = d.h * H + 16
                    return outer + "M " + x + " " + y + " L " + x + " " + (y + h) + " L " + (x + w) + " " + (y + h) + " L " + (x + w) + " " + y + " Z"
                }
            }
        }
    }

    // ---- Highlighter: one opaque stroke in a translucent layer, so overlaps do not darken -
    Shape {
        visible: ink.kind === "marker"
        x: ink.geo.box.x
        y: ink.geo.box.y
        width: Math.max(1, ink.geo.box.width)
        height: Math.max(1, ink.geo.box.height)
        preferredRendererType: Shape.CurveRenderer
        opacity: 0.42
        layer.enabled: visible
        ShapePath {
            strokeColor: ink.tint
            strokeWidth: ink.geo.thickness || 20
            fillColor: "transparent"
            capStyle: ShapePath.RoundCap
            joinStyle: ShapePath.RoundJoin
            PathPolyline { path: ink.kind === "marker" ? ink.visibleStrokes(ink.progress, ink.geo.box.x, ink.geo.box.y)[0] : [] }
        }
    }

    // ---- Lines: a soft shadow for contrast on any background, then the ink ----------------
    Shape {
        visible: ink.lineKind
        x: 1
        y: 1.5
        width: ink.width
        height: ink.height
        preferredRendererType: Shape.CurveRenderer
        ShapePath {
            strokeColor: Qt.rgba(0, 0, 0, 0.28)
            strokeWidth: ink.weight + 2.5
            fillColor: "transparent"
            capStyle: ShapePath.RoundCap
            joinStyle: ShapePath.RoundJoin
            PathPolyline { path: ink.vis[0] || [] }
        }
        ShapePath {
            strokeColor: Qt.rgba(0, 0, 0, 0.28)
            strokeWidth: ink.weight + 2.5
            fillColor: "transparent"
            capStyle: ShapePath.RoundCap
            joinStyle: ShapePath.RoundJoin
            PathPolyline { path: ink.vis[1] || [] }
        }
    }
    Shape {
        visible: ink.lineKind
        anchors.fill: parent
        preferredRendererType: Shape.CurveRenderer
        // The clean style keeps the old soft fill inside circles and boxes.
        ShapePath {
            strokeColor: "transparent"
            fillColor: Qt.rgba(ink.tint.r, ink.tint.g, ink.tint.b,
                               !ink.sketch && (ink.kind === "circle" || ink.kind === "box") ? 0.12 * ink.clamp((ink.age - ink.drawMs * 0.5) / 300, 0, 1) : 0)
            PathPolyline { path: !ink.sketch && (ink.kind === "circle" || ink.kind === "box") ? ink.visibleStrokes(1, 0, 0)[0] : [] }
        }
        ShapePath {
            strokeColor: ink.tint
            strokeWidth: ink.weight
            fillColor: "transparent"
            capStyle: ShapePath.RoundCap
            joinStyle: ShapePath.RoundJoin
            PathPolyline { path: ink.vis[0] || [] }
        }
        ShapePath {
            strokeColor: ink.tint
            strokeWidth: ink.weight
            fillColor: "transparent"
            capStyle: ShapePath.RoundCap
            joinStyle: ShapePath.RoundJoin
            PathPolyline { path: ink.vis[1] || [] }
        }
    }

    // ---- Labels next to lines ---------------------------------------------------------------
    PilotChip {
        id: lineChip
        readonly property var spot: {
            const d = ink.d, W = ink.stageW, H = ink.stageH
            switch (ink.kind) {
            case "circle": {
                const ry = Math.max(10, (d.ry || d.r || 0.02) * W) * (ink.sketch ? 1.12 : 1)
                return Qt.point(d.x * W - width / 2, d.y * H + ry + 10)
            }
            case "spotlight":
                if (d.shape === "circle")
                    return Qt.point(d.x * W - width / 2, d.y * H + Math.max(12, (d.r || 0.05) * W) + 14)
                return Qt.point(d.x * W, (d.y + d.h) * H + 14)
            case "box":
            case "marker": return Qt.point(d.x * W, d.y * H - height - 8)
            case "arrow": return Qt.point(d.x1 * W - width / 2, d.y1 * H + 12)
            case "underline": return Qt.point(Math.min(d.x1, d.x2) * W, Math.max(d.y1, d.y2) * H + 10)
            case "check":
            case "cross": return Qt.point(d.x * W + Math.max(10, (d.s || 0.02) * W) * 0.7, d.y * H - height / 2)
            case "pen": {
                const p = d.points && d.points.length ? d.points[d.points.length - 1] : [0, 0]
                return Qt.point(p[0] * W + 10, p[1] * H + 8)
            }
            default: return Qt.point(0, 0)
            }
        }
        visible: (ink.lineKind || ink.kind === "marker") && text.length > 0
        text: ink.d.label || ""
        tint: ink.tint
        x: ink.keepX(spot.x, width)
        y: ink.keepY(spot.y, height)
        opacity: ink.labelIn
    }

    // ---- Step badge: a numbered dot that pops in --------------------------------------------
    Item {
        id: step
        visible: ink.kind === "step"
        x: (ink.d.x || 0) * ink.stageW
        y: (ink.d.y || 0) * ink.stageH
        scale: ink.easeOutBack(ink.raw)
        Rectangle {
            x: -15 + 1
            y: -15 + 2
            width: 30
            height: 30
            radius: 15
            color: Qt.rgba(0, 0, 0, 0.3)
        }
        Rectangle {
            x: -15
            y: -15
            width: 30
            height: 30
            radius: 15
            color: ink.tint
            border.width: 2.5
            border.color: "white"
            Text {
                anchors.centerIn: parent
                text: ink.d.n !== undefined ? String(ink.d.n) : ""
                color: ink.d.color === "white" || ink.d.color === "yellow" ? "#141418" : "white"
                font.family: Theme.sans
                font.pixelSize: 15
                font.weight: Font.Bold
            }
        }
    }
    PilotChip {
        visible: ink.kind === "step" && text.length > 0
        text: ink.d.label || ""
        tint: ink.tint
        x: ink.keepX(step.x + 22, width)
        y: ink.keepY(step.y - height / 2, height)
        opacity: ink.clamp((ink.age - 180) / 220, 0, 1)
    }

    // ---- Text note ----------------------------------------------------------------------------
    Rectangle {
        visible: ink.kind === "text"
        readonly property real fade: ink.clamp(ink.age / 260, 0, 1)
        x: ink.keepX((ink.d.x || 0) * ink.stageW, width)
        y: ink.keepY((ink.d.y || 0) * ink.stageH, height) + (1 - fade) * 8
        opacity: fade
        width: Math.min(note.implicitWidth + 28, ink.stageW * 0.4)
        height: note.implicitHeight + 18
        radius: 12
        color: "#ee141418"
        border.width: 1
        border.color: Qt.rgba(ink.tint.r, ink.tint.g, ink.tint.b, 0.6)
        Text {
            id: note
            anchors.fill: parent
            anchors.margins: 9
            anchors.leftMargin: 14
            anchors.rightMargin: 14
            text: ink.d.text || ""
            wrapMode: Text.WordWrap
            color: ink.d.color === "accent" || !ink.d.color ? Qt.lighter(ink.tint, 1.35) : ink.tint
            font.family: Theme.sans
            font.pixelSize: 17
            font.weight: Font.DemiBold
        }
    }

    // ---- Laser pointer: a glowing dot with a short fading trail -----------------------------
    Item {
        id: laser
        visible: ink.kind === "pointer"
        readonly property point at: ink.kind === "pointer" ? ink.pointerAt(0) : Qt.point(0, 0)
        // A few pulses once it arrives, then it rests.
        readonly property real since: ink.age - ink.drawMs
        readonly property real pulse: since > 0 && since < 2400 ? Math.abs(Math.sin(since / 400 * Math.PI)) * (1 - since / 2400) : 0
        Repeater {
            model: ink.kind === "pointer" ? 10 : 0
            delegate: Rectangle {
                required property int index
                readonly property point p: ink.pointerAt((index + 1) * 24)
                readonly property real size: 12 - index * 0.9
                // Trail dots fade out once the dot stops.
                readonly property real moving: ink.clamp(1 - laser.since / 260, 0, 1)
                x: p.x - size / 2
                y: p.y - size / 2
                width: size
                height: size
                radius: size / 2
                color: ink.tint
                opacity: (0.42 - index * 0.04) * moving
            }
        }
        Rectangle {
            readonly property real size: 44 * (1 + 0.45 * laser.pulse)
            x: laser.at.x - size / 2
            y: laser.at.y - size / 2
            width: size
            height: size
            radius: size / 2
            color: Qt.rgba(ink.tint.r, ink.tint.g, ink.tint.b, 0.16 + 0.1 * laser.pulse)
        }
        Rectangle {
            x: laser.at.x - 13
            y: laser.at.y - 13
            width: 26
            height: 26
            radius: 13
            color: Qt.rgba(ink.tint.r, ink.tint.g, ink.tint.b, 0.35)
        }
        Rectangle {
            x: laser.at.x - 7
            y: laser.at.y - 7
            width: 14
            height: 14
            radius: 7
            color: Qt.lighter(ink.tint, 1.7)
            border.width: 3
            border.color: ink.tint
        }
        PilotChip {
            visible: text.length > 0
            text: ink.d.label || ""
            tint: ink.tint
            x: ink.keepX(laser.at.x + 22, width)
            y: ink.keepY(laser.at.y - height / 2 - 26, height)
            opacity: ink.clamp((laser.since) / 220, 0, 1)
        }
    }
}
