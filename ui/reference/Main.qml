import QtQuick
import QtQuick.Controls.Basic
import QtQuick.Layouts

ApplicationWindow {
    id: win
    visible: true
    width: 1180; height: 820
    minimumWidth: 880; minimumHeight: 560
    title: "Zene Status"
    color: pal.bg

    property var vm: null
    property string error: ""
    property int tab: backend.startTab
    property double now: Date.now() / 1000
    property bool showNoise: false
    readonly property int age: vm ? Math.max(0, Math.round(now - vm.epoch)) : -1
    readonly property bool stale: vm !== null && age > backend.refreshSeconds * 4

    QtObject {
        id: pal
        readonly property color bg: "#0c151a"
        readonly property color card: "#131f26"
        readonly property color raised: "#1a2931"
        readonly property color line: "#22343d"
        readonly property color text: "#e3eae8"
        readonly property color dim: "#8a9aa0"
        readonly property color faint: "#5d6e75"
        readonly property color ok: "#7fb7a6"
        readonly property color busy: "#b4e05c"
        readonly property color warn: "#e6b450"
        readonly property color bad: "#ef6b73"
        readonly property color info: "#7aa7d6"
    }
    function lv(level) {
        return ({ "ok": pal.ok, "busy": pal.busy, "warn": pal.warn, "bad": pal.bad, "info": pal.info })[level] || pal.faint;
    }
    function ago(s) {
        if (s < 0) return "";
        if (s < 5) return "just now";
        if (s < 90) return s + " s ago";
        return Math.round(s / 60) + " min ago";
    }

    Connections {
        target: backend
        function onUpdated(js) { win.vm = JSON.parse(js); win.error = ""; win.now = Date.now() / 1000; }
        function onFailed(msg) { win.error = msg; }
    }
    Timer { interval: 1000; running: true; repeat: true; onTriggered: win.now = Date.now() / 1000 }

    // ------------------------------------------------------------------ parts
    component T: Text {
        color: pal.text; font.pixelSize: 14; textFormat: Text.PlainText
        wrapMode: Text.Wrap
    }
    component Dim: T { color: pal.dim; font.pixelSize: 13 }
    component Dot: Rectangle {
        property string level: "ok"
        width: 9; height: 9; radius: 4.5; color: win.lv(level)
    }
    component Card: Rectangle {
        id: card
        property string title: ""
        property string hint: ""
        default property alias content: body.data
        Layout.fillWidth: true
        Layout.alignment: Qt.AlignTop
        implicitHeight: col.implicitHeight + 36
        radius: 20; color: pal.card
        border.width: 1; border.color: pal.line
        ColumnLayout {
            id: col
            anchors.fill: parent; anchors.margins: 18
            spacing: 12
            RowLayout {
                visible: card.title !== ""
                Layout.fillWidth: true
                T { text: card.title; font.pixelSize: 13; font.weight: Font.DemiBold; color: pal.dim; font.capitalization: Font.AllUppercase; font.letterSpacing: 0.8 }
                Item { Layout.fillWidth: true }
                Dim { text: card.hint; font.pixelSize: 12; color: pal.faint }
            }
            ColumnLayout { id: body; Layout.fillWidth: true; spacing: 10 }
        }
    }
    component Bar: ColumnLayout {
        property string name
        property real pct: 0
        property string note: ""
        property string level: "ok"
        property string valueText: pct.toFixed(0) + " %"
        Layout.fillWidth: true
        spacing: 5
        RowLayout {
            Layout.fillWidth: true
            T { text: name; font.weight: Font.Medium }
            Item { Layout.fillWidth: true }
            T { text: valueText; color: win.lv(level); font.weight: Font.DemiBold }
        }
        Rectangle {
            Layout.fillWidth: true; height: 8; radius: 4; color: pal.raised
            Rectangle {
                width: Math.max(pct > 0 ? 8 : 0, parent.width * Math.min(100, Math.max(0, pct)) / 100)
                height: parent.height; radius: 4; color: win.lv(level)
            }
        }
        Dim { visible: note !== ""; text: note; Layout.fillWidth: true; font.pixelSize: 12 }
    }
    component Pill: Rectangle {
        property string label
        property bool on: false
        signal clicked()
        implicitWidth: pl.implicitWidth + 30; implicitHeight: 34; radius: 17
        color: on ? pal.raised : (ma.containsMouse ? "#16242b" : "transparent")
        border.width: on ? 1 : 0; border.color: pal.line
        T { id: pl; anchors.centerIn: parent; text: label; color: on ? pal.text : pal.dim; font.weight: on ? Font.DemiBold : Font.Normal }
        MouseArea { id: ma; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: parent.clicked() }
    }
    component Action: Rectangle {
        property string label
        property string what
        implicitWidth: al.implicitWidth + 28; implicitHeight: 36; radius: 18
        color: am.containsMouse ? "#22353e" : pal.raised
        border.width: 1; border.color: pal.line
        T { id: al; anchors.centerIn: parent; text: label; font.pixelSize: 13 }
        MouseArea { id: am; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: backend.open(what) }
    }
    component KV: RowLayout {
        property string k
        property string v
        property string level: ""
        Layout.fillWidth: true; spacing: 10
        Dim { text: k; Layout.preferredWidth: 150; Layout.alignment: Qt.AlignTop }
        Dot { visible: level !== ""; level: parent.level; Layout.alignment: Qt.AlignTop; Layout.topMargin: 5 }
        T { text: v; Layout.fillWidth: true }
    }
    component Page: Flickable {
        default property alias content: pcol.data
        contentWidth: width
        contentHeight: pcol.implicitHeight + 28
        clip: true
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
        ColumnLayout { id: pcol; x: 24; width: parent.width - 48; spacing: 14 }
    }

    // ------------------------------------------------------------------ layout
    ColumnLayout {
        anchors.fill: parent
        spacing: 0

        // header
        ColumnLayout {
            Layout.fillWidth: true
            Layout.margins: 24; Layout.bottomMargin: 14
            spacing: 16
            RowLayout {
                Layout.fillWidth: true
                spacing: 14
                Rectangle {
                    width: 16; height: 16; radius: 8
                    color: win.vm ? (win.stale ? pal.faint : win.lv(win.vm.headline.level)) : pal.faint
                    Layout.alignment: Qt.AlignTop; Layout.topMargin: 9
                }
                ColumnLayout {
                    Layout.fillWidth: true; spacing: 3
                    T { text: win.vm ? win.vm.headline.text : (win.error ? "Status could not be read" : "Reading status…"); font.pixelSize: 26; font.weight: Font.DemiBold; Layout.fillWidth: true }
                    Dim { text: win.vm ? win.vm.headline.sub : win.error; Layout.fillWidth: true }
                }
                ColumnLayout {
                    spacing: 2
                    T {
                        Layout.alignment: Qt.AlignRight
                        text: win.vm ? "Updated " + win.vm.at : ""
                        font.pixelSize: 13; color: win.stale || win.error ? pal.warn : pal.dim
                    }
                    Dim {
                        Layout.alignment: Qt.AlignRight; font.pixelSize: 12
                        color: win.stale || win.error ? pal.warn : pal.faint
                        text: win.error ? "last read failed" : win.stale ? "stale · " + win.ago(win.age) : backend.busy ? "reading…" : win.ago(win.age)
                    }
                }
                Rectangle {
                    // dev mode: stops the services Zene development does not need (qwen/dev-mode.sh); click again to restore them
                    property bool on: backend.devMode
                    implicitWidth: dl.implicitWidth + 28; implicitHeight: 36; radius: 18
                    color: on ? pal.busy : (dm.containsMouse ? "#22353e" : pal.raised); border.width: 1; border.color: pal.line
                    T { id: dl; anchors.centerIn: parent; text: parent.on ? "Dev mode ON" : "Dev mode"; font.pixelSize: 13; color: parent.on ? pal.bg : pal.text }
                    MouseArea { id: dm; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: backend.toggleDevMode() }
                }
                Rectangle {
                    width: 36; height: 36; radius: 18
                    color: rm.containsMouse ? "#22353e" : pal.raised; border.width: 1; border.color: pal.line
                    T { anchors.centerIn: parent; text: "↻"; font.pixelSize: 18; color: backend.busy ? pal.faint : pal.text }
                    MouseArea { id: rm; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: backend.refresh() }
                }
            }
            // health chips
            Flow {
                Layout.fillWidth: true
                spacing: 8
                Repeater {
                    model: win.vm ? win.vm.health : []
                    Rectangle {
                        height: 34; radius: 17; color: pal.card; border.width: 1; border.color: pal.line
                        width: chip.implicitWidth + 26
                        RowLayout {
                            id: chip; anchors.centerIn: parent; spacing: 8
                            Dot { level: modelData.level }
                            Dim { text: modelData.label; wrapMode: Text.NoWrap }
                            T { text: modelData.value; font.weight: Font.Medium; wrapMode: Text.NoWrap; elide: Text.ElideRight; Layout.maximumWidth: 260 }
                        }
                    }
                }
            }
            RowLayout {
                spacing: 4
                Repeater {
                    model: ["Overview", "Work", "Resources", "Activity"]
                    Pill { label: modelData; on: win.tab === index; onClicked: win.tab = index }
                }
            }
        }
        Rectangle { Layout.fillWidth: true; height: 1; color: pal.line }

        StackLayout {
            Layout.fillWidth: true; Layout.fillHeight: true
            Layout.topMargin: 16
            currentIndex: win.tab

            // ============================================================ Overview
            Page {
                Card {
                    title: "Needs attention"
                    hint: win.vm ? (win.vm.attention.length ? win.vm.attention.length + (win.vm.attention.length === 1 ? " item" : " items") : "") : ""
                    RowLayout {
                        visible: !win.vm || win.vm.attention.length === 0
                        spacing: 10
                        Dot { level: "ok" }
                        T { text: win.vm ? "Nothing needs you right now." : "…"; color: pal.dim }
                    }
                    Repeater {
                        model: win.vm ? win.vm.attention : []
                        RowLayout {
                            Layout.fillWidth: true; spacing: 10
                            Dot { level: modelData.level; Layout.alignment: Qt.AlignTop; Layout.topMargin: 5 }
                            T { text: modelData.text; Layout.fillWidth: true }
                        }
                    }
                }

                RowLayout {
                    Layout.fillWidth: true; spacing: 14
                    Repeater {
                        model: win.vm ? win.vm.numbers : []
                        Rectangle {
                            Layout.fillWidth: true; Layout.preferredWidth: 10
                            implicitHeight: nc.implicitHeight + 32
                            radius: 20; color: pal.card; border.width: 1; border.color: pal.line
                            ColumnLayout {
                                id: nc; anchors.fill: parent; anchors.margins: 16; spacing: 2
                                T { text: modelData.value; font.pixelSize: 32; font.weight: Font.DemiBold }
                                T { text: modelData.label; font.weight: Font.Medium }
                                Dim { text: modelData.sub; font.pixelSize: 12; Layout.fillWidth: true }
                            }
                        }
                    }
                }

                RowLayout {
                    Layout.fillWidth: true; spacing: 14
                    // working now
                    Card {
                        Layout.preferredWidth: 10
                        title: "Working now"
                        hint: win.vm ? win.vm.lanes.filter(l => l.level === "off").length + " lanes switched off" : ""
                        Repeater {
                            model: win.vm ? win.vm.lanes.filter(l => l.level !== "off") : []
                            RowLayout {
                                Layout.fillWidth: true; spacing: 10
                                Dot { level: modelData.level; Layout.alignment: Qt.AlignTop; Layout.topMargin: 5 }
                                ColumnLayout {
                                    Layout.fillWidth: true; spacing: 1
                                    T { text: modelData.name; font.weight: Font.DemiBold }
                                    T { text: modelData.state; Layout.fillWidth: true; color: modelData.level === "busy" ? pal.text : pal.dim }
                                }
                                Dim { text: modelData.model.replace("claude-", "") + (modelData.effort ? " · " + modelData.effort : ""); font.pixelSize: 12; Layout.alignment: Qt.AlignTop; Layout.topMargin: 2; wrapMode: Text.NoWrap }
                            }
                        }
                        Dim { visible: win.vm !== null && win.vm.lanes.filter(l => l.level !== "off").length === 0; text: "No lane is switched on." }
                        Rectangle { Layout.fillWidth: true; height: 1; color: pal.line; visible: win.vm !== null && win.vm.sessions.length > 0 }
                        Repeater {
                            model: win.vm ? win.vm.sessions : []
                            RowLayout {
                                Layout.fillWidth: true; spacing: 10
                                Dot { level: "busy"; Layout.alignment: Qt.AlignTop; Layout.topMargin: 5 }
                                ColumnLayout {
                                    Layout.fillWidth: true; spacing: 1
                                    T { text: modelData.who + " · " + modelData.item; font.weight: Font.DemiBold; Layout.fillWidth: true }
                                    Dim { text: modelData.detail.trim() + " · " + modelData.role; Layout.fillWidth: true }
                                }
                                Dim { text: modelData.min + " min"; font.pixelSize: 12; Layout.alignment: Qt.AlignTop; wrapMode: Text.NoWrap }
                            }
                        }
                    }
                    // milestone
                    Repeater {
                        model: win.vm ? win.vm.milestones.slice(0, 1) : []
                        Card {
                            Layout.preferredWidth: 10
                            title: "Milestone · " + modelData.name
                            hint: modelData.done + " of " + modelData.total + " done"
                            RowLayout {
                                Layout.fillWidth: true; spacing: 4
                                Repeater {
                                    model: modelData.items
                                    Rectangle { Layout.fillWidth: true; height: 8; radius: 4; color: modelData.done ? pal.busy : pal.raised }
                                }
                            }
                            Dim { text: modelData.ready ? "Ready." : "Still open:"; visible: modelData.ready || modelData.done < modelData.total }
                            Repeater {
                                model: modelData.items.filter(i => !i.done)
                                RowLayout {
                                    Layout.fillWidth: true; spacing: 10
                                    Rectangle { width: 14; height: 14; radius: 7; color: "transparent"; border.width: 2; border.color: pal.warn; Layout.alignment: Qt.AlignTop; Layout.topMargin: 3 }
                                    ColumnLayout {
                                        Layout.fillWidth: true; spacing: 1
                                        T { text: modelData.label; Layout.fillWidth: true }
                                        Dim { visible: modelData.sub !== ""; text: modelData.sub; font.pixelSize: 12 }
                                    }
                                }
                            }
                            Dim {
                                Layout.fillWidth: true; font.pixelSize: 12; color: pal.faint
                                text: "Done: " + modelData.items.filter(i => i.done).map(i => i.label).join(" · ")
                                visible: modelData.done > 0
                            }
                        }
                    }
                }

                Card {
                    title: "Progress"
                    hint: win.vm ? "all time: " + win.vm.totals.fix_verdicts + " fix verdicts, " + win.vm.totals.features + " features" : ""
                    RowLayout {
                        Layout.fillWidth: true; spacing: 28
                        Repeater {
                            model: win.vm && win.vm.progress ? [
                                { n: "Bugs", p: win.vm.progress.bugs }, { n: "Features", p: win.vm.progress.features }] : []
                            Bar {
                                Layout.preferredWidth: 10
                                name: modelData.n
                                pct: modelData.p.pct; level: "busy"
                                valueText: modelData.p.done + " " + modelData.p.done_word + " · " + modelData.p.left + " left"
                                note: "last 24 h: " + modelData.p.rate + " " + modelData.p.done_word
                                      + (modelData.p.extra ? " · " + modelData.p.extra : "")
                                      + (modelData.p.eta ? " · at this rate: " + modelData.p.eta : "")
                            }
                        }
                    }
                }
            }

            // ============================================================ Work
            Page {
                Card {
                    title: "Lanes"
                    hint: win.vm ? win.vm.lanes.length + " configured" : ""
                    Repeater {
                        model: win.vm ? win.vm.lanes.slice().sort((a, b) => (a.level === "off") - (b.level === "off")) : []
                        RowLayout {
                            Layout.fillWidth: true; spacing: 10
                            opacity: modelData.level === "off" ? 0.55 : 1
                            Dot { level: modelData.level }
                            T { text: modelData.name; font.weight: Font.DemiBold; Layout.preferredWidth: 150; elide: Text.ElideRight; wrapMode: Text.NoWrap }
                            T { text: modelData.state; Layout.fillWidth: true; Layout.preferredWidth: 220; elide: Text.ElideRight; wrapMode: Text.NoWrap }
                            Dim { text: modelData.model.replace("claude-", "") + " " + modelData.effort; Layout.preferredWidth: 200; elide: Text.ElideRight; wrapMode: Text.NoWrap }
                            Dim { text: modelData.account; Layout.preferredWidth: 150; elide: Text.ElideRight; wrapMode: Text.NoWrap }
                        }
                    }
                }
                RowLayout {
                    Layout.fillWidth: true; spacing: 14
                    Card {
                        Layout.preferredWidth: 10
                        title: "Merge train"
                        KV { k: "State"; v: win.vm ? win.vm.train.state : ""; level: win.vm ? win.vm.train.level : "" }
                        Repeater { model: win.vm ? win.vm.train.lines : []; KV { k: index === 0 ? "Fix base" : "Last line"; v: modelData } }
                        KV { k: "Hosted CI"; v: win.vm ? (win.vm.train.ci || "no data") : ""; level: win.vm ? win.vm.train.ci_level : "" }
                        Flow {
                            Layout.fillWidth: true; spacing: 6
                            Repeater {
                                model: win.vm ? win.vm.train.runs : []
                                Rectangle {
                                    height: 28; radius: 14; color: pal.raised; width: rr.implicitWidth + 22
                                    RowLayout { id: rr; anchors.centerIn: parent; spacing: 7
                                        Dot { level: modelData.level }
                                        T { text: modelData.name; font.pixelSize: 12; wrapMode: Text.NoWrap }
                                        Dim { text: modelData.status; font.pixelSize: 12; wrapMode: Text.NoWrap } }
                                }
                            }
                        }
                    }
                    Card {
                        Layout.preferredWidth: 10
                        title: "Claude accounts"
                        Repeater {
                            model: win.vm ? win.vm.accounts : []
                            ColumnLayout {
                                Layout.fillWidth: true; spacing: 1
                                T { text: modelData.name; font.weight: Font.DemiBold }
                                Dim { text: modelData.status; Layout.fillWidth: true }
                                Dim { text: "lanes: " + modelData.lanes; Layout.fillWidth: true; color: pal.faint }
                            }
                        }
                        Rectangle { Layout.fillWidth: true; height: 1; color: pal.line }
                        Repeater { model: win.vm ? win.vm.schedule : []; KV { k: modelData.model; v: modelData.text; level: modelData.level } }
                        Repeater { model: win.vm ? win.vm.background : []; KV { k: modelData.label; v: modelData.value } }
                    }
                }
                Card {
                    title: "Feature inventory"
                    hint: win.vm ? win.vm.tiers : ""
                    Dim { text: win.vm ? win.vm.queue_line : ""; Layout.fillWidth: true }
                    Flow {
                        Layout.fillWidth: true; spacing: 8
                        Repeater {
                            model: win.vm ? win.vm.ladder : []
                            Rectangle {
                                height: 54; radius: 16; color: pal.raised; width: Math.max(120, lc.implicitWidth + 28)
                                ColumnLayout { id: lc; anchors.centerIn: parent; spacing: 0
                                    T { text: modelData.value; font.pixelSize: 18; font.weight: Font.DemiBold; Layout.alignment: Qt.AlignHCenter }
                                    Dim { text: modelData.label; font.pixelSize: 12; Layout.alignment: Qt.AlignHCenter; wrapMode: Text.NoWrap } }
                            }
                        }
                    }
                }
                RowLayout {
                    Layout.fillWidth: true; spacing: 14
                    Card {
                        Layout.preferredWidth: 10
                        title: "Last 24 hours"
                        Repeater { model: win.vm ? win.vm.v24 : []; KV { k: modelData.label; v: modelData.value } }
                    }
                    Card {
                        Layout.preferredWidth: 10
                        title: "On the current train"
                        Repeater { model: win.vm ? win.vm.delivered : []; KV { k: modelData.label; v: modelData.value } }
                    }
                }
            }

            // ============================================================ Resources
            Page {
                RowLayout {
                    Layout.fillWidth: true; spacing: 14
                    Card {
                        Layout.preferredWidth: 10
                        title: "Plan quotas"
                        hint: "amber from 75 %, red from 90 %"
                        Repeater { model: win.vm ? win.vm.quotas : []; Bar { name: modelData.name; pct: modelData.pct; note: modelData.note; level: modelData.level } }
                    }
                    Card {
                        Layout.preferredWidth: 10
                        title: "This machine"
                        Repeater { model: win.vm ? win.vm.machine : []; Bar { name: modelData.name; pct: modelData.pct; note: modelData.note; level: modelData.level } }
                        Dim { visible: win.vm !== null && win.vm.top !== ""; text: win.vm ? "Busiest other programs (cores): " + win.vm.top : ""; Layout.fillWidth: true }
                        Repeater {
                            model: win.vm ? win.vm.builds : []
                            KV { k: modelData.kind + " · " + modelData.by; v: modelData.where + " " + modelData.target + " · " + modelData.cores + " cores · " + modelData.min + " min"; level: "busy" }
                        }
                    }
                }
                Card {
                    title: "Plan value"
                    hint: "what each plan's allowance is worth at API prices"
                    visible: win.vm !== null && win.vm.plan_value.length > 0
                    Repeater {
                        model: win.vm ? win.vm.plan_value : []
                        RowLayout {
                            Layout.fillWidth: true; spacing: 12
                            T { text: modelData.plan; font.weight: Font.DemiBold; Layout.preferredWidth: 200; Layout.alignment: Qt.AlignTop }
                            ColumnLayout {
                                Layout.fillWidth: true; spacing: 1
                                T { text: modelData.week; Layout.fillWidth: true }
                                Dim { text: modelData.per_pct; Layout.fillWidth: true; font.pixelSize: 12 }
                            }
                            T { text: modelData.multiple; color: pal.busy; font.pixelSize: 18; font.weight: Font.DemiBold; Layout.alignment: Qt.AlignTop }
                        }
                    }
                }
            }

            // (plan value sits under the two resource cards)
            // ============================================================ Activity
            Page {
                Card {
                    title: "Open"
                    Flow {
                        Layout.fillWidth: true; spacing: 8
                        Action { label: "All bugs & features (classic window)"; what: "classic" }
                        Action { label: "Zene control room"; what: "control" }
                        Action { label: "Agent Orchestrator"; what: "ao" }
                        Action { label: "Fix loop journal"; what: "fixlog" }
                        Action { label: "Train journal"; what: "trainlog" }
                        Action { label: "Daily digest"; what: "digest" }
                        Action { label: "Logs folder"; what: "logs" }
                        Action { label: "Pipeline folder"; what: "pipeline" }
                    }
                    Rectangle { Layout.fillWidth: true; height: 1; color: pal.line }
                    RowLayout {
                        Layout.fillWidth: true; spacing: 12
                        Action { label: "Rune prototype · Claude Fable 5.2 · medium"; what: "rune" }
                        Dim { text: "Starts the isolated redesign agent in a terminal. Uses the selected Claude account."; Layout.fillWidth: true; font.pixelSize: 12 }
                    }
                }
                Card {
                    title: "Recent events"
                    hint: win.vm ? win.vm.events.filter(e => e.noise).length + " autoscale lines " + (win.showNoise ? "shown" : "hidden") : ""
                    Repeater {
                        model: win.vm ? win.vm.events.filter(e => win.showNoise || !e.noise) : []
                        RowLayout {
                            Layout.fillWidth: true; spacing: 12
                            Dim { text: modelData.t; font.family: "monospace"; Layout.alignment: Qt.AlignTop }
                            T { text: modelData.msg; Layout.fillWidth: true; color: modelData.noise ? pal.dim : pal.text }
                        }
                    }
                    Dim { visible: win.vm !== null && win.vm.events.filter(e => win.showNoise || !e.noise).length === 0; text: "Nothing but autoscale lines recently." }
                    Pill { label: win.showNoise ? "Hide autoscale lines" : "Show autoscale lines"; on: true; onClicked: win.showNoise = !win.showNoise }
                }
                Card {
                    title: "Pipeline notes"
                    Repeater { model: win.vm ? win.vm.pipeline_notes.concat(win.vm.notes) : []; Dim { text: modelData; Layout.fillWidth: true } }
                }
            }
        }
    }
}
