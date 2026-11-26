import QtQuick
import QtQuick.Layouts
import org.kde.plasma.plasmoid
import org.kde.plasma.core as PlasmaCore
import org.kde.plasma.components as PC3
import org.kde.plasma.plasma5support as P5Support
import org.kde.kirigami as Kirigami

// KADS Status: the headline of the KADS view model on the panel. Click opens KADS GUI.
// Read-only: runs kads-bar (`kads status --view-model`) once a minute.
PlasmoidItem {
    id: root
    readonly property string app: "$HOME/.local/share/kads/bin/kads-bar"
    readonly property string readCmd: app + " --json"
    readonly property int refreshSeconds: 60
    readonly property int staleSeconds: 200

    property var vm: null
    property string error: ""
    property double nowS: Date.now() / 1000
    property bool loading: false
    readonly property int ageS: vm ? Math.max(0, Math.round(nowS - vm.epoch)) : -1
    readonly property bool stale: vm !== null && ageS > staleSeconds
    readonly property int nAtt: vm ? vm.attention.filter(a => a.level !== "info").length : 0
    readonly property string level: vm === null ? "none" : stale ? "stale" : vm.headline.level
    readonly property color levelColor: ({ "ok": "#7fb7a6", "busy": "#b4e05c", "warn": "#e6b450", "bad": "#ef6b73" })[level] || Kirigami.Theme.disabledTextColor

    function refresh() { loading = true; exec.connectSource(readCmd); }
    // Owner 2026-11-23: always a fresh window. Close any open status window (process name exactly
    // kads-gui), then start a new one, so the window never shows an old session or an old binary.
    function openWindow() { exec.connectSource("pkill -x kads-gui; sleep 0.3; \"$HOME/.local/share/kads/bin/kads-gui\" >/dev/null 2>&1 &"); }

    P5Support.DataSource {
        id: exec
        engine: "executable"
        onNewData: (source, data) => {
            disconnectSource(source);
            if (source !== root.readCmd) return;
            root.loading = false;
            try { root.vm = JSON.parse(data["stdout"]); root.error = ""; }
            catch (e) { root.error = "no status" + (data["stderr"] ? ": " + String(data["stderr"]).slice(-160) : ""); }
            root.nowS = Date.now() / 1000;
        }
    }
    Timer { interval: root.refreshSeconds * 1000; running: true; repeat: true; triggeredOnStart: true; onTriggered: root.refresh() }
    Timer { interval: 10000; running: true; repeat: true; onTriggered: root.nowS = Date.now() / 1000 }

    preferredRepresentation: compactRepresentation
    toolTipMainText: vm ? vm.headline.text : "KADS Status"
    toolTipSubText: vm ? (vm.attention.map(a => "• " + a.text).join("\n") + (vm.attention.length ? "\n" : "")
                          + "Updated " + vm.at + (stale ? " (stale)" : "") + " · click to open KADS GUI")
                       : (error || "reading…")

    compactRepresentation: MouseArea {
        id: compact
        readonly property bool vertical: Plasmoid.formFactor === PlasmaCore.Types.Vertical
        Layout.minimumWidth: vertical ? 0 : row.implicitWidth + Kirigami.Units.largeSpacing * 2
        Layout.preferredWidth: Layout.minimumWidth
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: root.openWindow()
        Rectangle {
            anchors.fill: parent; anchors.topMargin: 3; anchors.bottomMargin: 3
            radius: height / 2
            color: Kirigami.Theme.textColor
            opacity: compact.containsMouse ? 0.10 : 0
            Behavior on opacity { NumberAnimation { duration: 120 } }
        }
        RowLayout {
            id: row
            anchors.centerIn: parent
            spacing: Kirigami.Units.smallSpacing * 1.5
            Rectangle { width: 9; height: 9; radius: 4.5; color: root.levelColor; opacity: root.loading ? 0.55 : 1 }
            PC3.Label {
                visible: !compact.vertical
                text: root.vm ? root.vm.headline.text : (root.error ? "No status" : "…")
                font.weight: Font.Medium
            }
            Rectangle {
                visible: !compact.vertical && root.nAtt > 0
                implicitWidth: att.implicitWidth + 12; implicitHeight: att.implicitHeight + 2; radius: height / 2
                color: Qt.rgba(0.9, 0.7, 0.31, 0.22)
                PC3.Label { id: att; anchors.centerIn: parent; text: root.nAtt + " to check"; color: "#e6b450"; font: Kirigami.Theme.smallFont }
            }
            PC3.Label { visible: !compact.vertical && root.stale; text: "stale"; opacity: 0.6; font: Kirigami.Theme.smallFont }
        }
    }
    fullRepresentation: Item {}
}
