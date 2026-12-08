// ears dev mode: the letter you dictate, filed as a GitHub issue on ears,
// and the ears agent it goes to. Started by `ears-dev start`; reads the state
// ears-dev writes ($EARS_DEV_STATE, default $XDG_RUNTIME_DIR/ears/dev.json)
// and the live partial from ears' subtitle.json. Click to close.
// Accent: dev mode's green and purple. Nothing animates at rest.
import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Wayland
import Quickshell.Hyprland

ShellRoot {
    PanelWindow {
        id: win
        readonly property string runDir: Quickshell.env("EARS_DEV_RUN") || ((Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/ears")
        readonly property string statePath: Quickshell.env("EARS_DEV_STATE") || runDir + "/dev.json"
        readonly property color green: "#4ade80"
        readonly property color purple: "#a78bfa"
        readonly property color greenTint: Qt.rgba(74 / 255, 222 / 255, 128 / 255, 0.14)
        readonly property color purpleTint: Qt.rgba(167 / 255, 139 / 255, 250 / 255, 0.16)

        screen: Quickshell.screens.find(s => s.name === (Quickshell.env("HAIOS_UI_SCREEN") || Hyprland.focusedMonitor?.name)) ?? Quickshell.screens[0]
        WlrLayershell.layer: WlrLayer.Overlay
        WlrLayershell.namespace: "ears-dev"
        WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
        exclusionMode: ExclusionMode.Ignore
        anchors { top: true; right: true }
        margins { top: 70; right: 40 }
        color: "transparent"
        implicitWidth: 640
        implicitHeight: 520

        // ------------------------------------------------------------ data
        property var st: ({ state: "drafting", letter: "" })
        property string partial: ""
        property int lastSeq: -1
        readonly property string phase: st.state || "drafting"
        readonly property bool drafting: phase === "drafting"
        readonly property bool issued: ["filed", "notifying", "queued", "delivered", "reading", "unread", "no-agent"].indexOf(phase) >= 0
        readonly property bool toAgent: ["notifying", "queued", "delivered", "reading", "unread"].indexOf(phase) >= 0
        readonly property var agent: st.agent || null
        readonly property bool agentBusy: agent !== null && agent.status === "busy" && phase !== "reading"
        readonly property string kind: st.kind || (/\b(bug|broken|error|crash|fails|wrong|not working|doesn'?t work)\b/i.test(st.letter || "") ? "bug" : "enhancement")

        FileView {
            path: win.statePath
            watchChanges: true
            onFileChanged: reload()
            onLoaded: {
                try { win.st = JSON.parse(text()); } catch (e) {}
                if (!win.drafting) win.partial = "";
            }
        }
        FileView {
            path: win.runDir + "/subtitle.json"
            watchChanges: true
            onFileChanged: reload()
            onLoaded: {
                let s;
                try { s = JSON.parse(text()); } catch (e) { return; }
                if (!win.drafting || s.command) { win.partial = ""; return; }
                win.partial = s.final ? "" : (s.text || "");
                win.lastSeq = s.seq ?? -1;
                caret.wake();
            }
        }

        // ------------------------------------------------------------ the card
        Rectangle {
            id: card
            anchors.fill: parent
            radius: Theme.radiusCard
            // nearly opaque: a letter is read, not glanced through
            color: "#05090d"
            border.width: Theme.borderThin
            border.color: win.drafting ? win.purple : (win.phase === "failed" ? Theme.bad : win.green)
            Behavior on border.color { ColorAnimation { duration: 400 } }

            MouseArea { anchors.fill: parent; onClicked: Qt.quit() }

            // dev mode's two colours, as a band across the top
            Row {
                anchors { top: parent.top; left: parent.left; right: parent.right; margins: 1 }
                height: 4
                Rectangle { width: parent.width / 2; height: 4; color: win.green; radius: 2 }
                Rectangle { width: parent.width / 2; height: 4; color: win.purple; radius: 2 }
            }

            // eyebrow
            Row {
                x: 24; y: 18; spacing: 10
                Rectangle { width: 9; height: 9; radius: 5; y: 4; color: win.green }
                Rectangle { width: 9; height: 9; radius: 5; y: 4; color: win.purple }
                Text {
                    text: "EARS DEV MODE" + (win.st.dry ? "  ·  dry run" : "")
                    color: Theme.muted; font.family: Theme.fontMono
                    font.pixelSize: Theme.sizeEyebrow; font.letterSpacing: 2
                }
            }
            Text {
                anchors { right: parent.right; top: parent.top; rightMargin: 22; topMargin: 16 }
                text: {
                    switch (win.phase) {
                    case "drafting": return "listening";
                    case "filing": return "filing";
                    case "filed": return "opened";
                    case "notifying": return "sending";
                    case "queued": return "queued";
                    case "delivered": return "nudged";
                    case "reading": return "picked up";
                    case "unread": return "still queued";
                    case "no-agent": return "opened";
                    case "cancelled": return "discarded";
                    case "left": return "draft kept";
                    case "failed": return "failed";
                    }
                    return win.phase;
                }
                color: win.phase === "failed" ? Theme.bad : (win.drafting ? win.purple : win.green)
                font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption
            }

            // ------------------------------------------------ the letter
            Item {
                id: letter
                x: 24; y: 52
                width: card.width - 48
                height: 410
                transformOrigin: Item.Top
                opacity: win.drafting || win.phase === "left" ? 1 : (win.phase === "cancelled" ? 0 : 0)
                scale: win.drafting || win.phase === "left" ? 1 : 0.92
                // folding: the page closes towards its top edge
                transform: Scale {
                    id: fold
                    origin.y: 0
                    yScale: win.drafting || win.phase === "left" || win.phase === "cancelled" ? 1 : 0.06
                    Behavior on yScale { NumberAnimation { duration: 650; easing.type: Easing.InOutCubic } }
                }
                Behavior on opacity { NumberAnimation { duration: 700 } }
                Behavior on scale { NumberAnimation { duration: 650; easing.type: Easing.InOutCubic } }

                Rectangle {
                    anchors.fill: parent
                    radius: Theme.radiusSmall
                    color: Qt.rgba(1, 1, 1, 0.035)
                    border.width: 1
                    border.color: Qt.rgba(1, 1, 1, 0.07)
                }
                Text {
                    id: dear
                    x: 18; y: 14
                    text: "Dear ears,"
                    color: win.purple
                    font.family: Theme.fontMono; font.pixelSize: 17; font.italic: true
                }
                Flickable {
                    id: page
                    x: 18; y: 46
                    width: parent.width - 36; height: parent.height - 92
                    clip: true
                    contentHeight: body.implicitHeight
                    interactive: false
                    contentY: Math.max(0, body.implicitHeight - height)
                    Behavior on contentY { NumberAnimation { duration: 200 } }
                    Text {
                        id: body
                        width: page.width
                        wrapMode: Text.Wrap
                        textFormat: Text.StyledText
                        font.family: Theme.fontMono; font.pixelSize: 15
                        lineHeight: 1.25
                        color: Theme.ink
                        function esc(s) { return (s || "").replace(/&/g, "&amp;").replace(/</g, "&lt;"); }
                        text: {
                            const l = esc(win.st.letter);
                            const p = esc(win.partial);
                            const c = caret.on ? "<font color='" + win.green + "'>▍</font>" : "<font color='transparent'>▍</font>";
                            if (!l && !p) return "<font color='" + Theme.faint + "'>Say what to fix or add. Say <b>send</b> when done.</font>" + c;
                            return l + (p ? " <font color='" + Theme.muted + "'>" + p + "</font>" : "") + c;
                        }
                    }
                }
                Text {
                    anchors { left: parent.left; bottom: parent.bottom; leftMargin: 18; bottomMargin: 12 }
                    text: "Markus, by voice"
                    color: Theme.faint; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption; font.italic: true
                }
                // what it will be filed as, live
                Rectangle {
                    anchors { right: parent.right; bottom: parent.bottom; rightMargin: 14; bottomMargin: 10 }
                    width: kindText.implicitWidth + 18; height: 20; radius: 10
                    color: win.kind === "bug" ? Qt.rgba(248 / 255, 113 / 255, 113 / 255, 0.16) : win.greenTint
                    border.width: 1; border.color: win.kind === "bug" ? Theme.bad : win.green
                    Text {
                        id: kindText
                        anchors.centerIn: parent
                        text: win.kind
                        color: win.kind === "bug" ? Theme.bad : win.green
                        font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption
                    }
                }
            }

            // ------------------------------------------------ the issue
            Item {
                id: issue
                x: 24; width: card.width - 48; height: 118
                y: win.issued || win.phase === "filing" ? 60 : 120
                opacity: (win.issued || win.phase === "filing" || win.phase === "failed") ? 1 : 0
                Behavior on y { NumberAnimation { duration: 600; easing.type: Easing.OutBack } }
                Behavior on opacity { SequentialAnimation { PauseAnimation { duration: 350 } NumberAnimation { duration: 400 } } }

                Rectangle {
                    anchors.fill: parent
                    radius: Theme.radiusSmall
                    color: win.purpleTint
                    border.width: 1
                    border.color: win.phase === "failed" ? Theme.bad : win.green
                }
                // the "issue opened" glyph: a ring with a dot
                Item {
                    x: 18; y: 20; width: 26; height: 26
                    Rectangle { anchors.fill: parent; radius: 13; color: "transparent"; border.width: 2.5
                        border.color: win.phase === "filing" ? Theme.muted : (win.phase === "failed" ? Theme.bad : win.green) }
                    Rectangle { anchors.centerIn: parent; width: 8; height: 8; radius: 4
                        color: win.phase === "filing" ? Theme.muted : (win.phase === "failed" ? Theme.bad : win.green) }
                    RotationAnimator on rotation { from: 0; to: 360; duration: 1200; loops: Animation.Infinite; running: win.phase === "filing" }
                }
                Text {
                    x: 56; y: 14; width: parent.width - 72
                    text: win.phase === "failed" ? "Could not file it" : (win.st.title || "")
                    elide: Text.ElideRight
                    color: Theme.ink; font.family: Theme.fontMono; font.pixelSize: 16; font.bold: true
                }
                Text {
                    x: 56; y: 40; width: parent.width - 72
                    text: win.phase === "filing" ? "filing on " + (win.st.repo || "heiervang-technologies/ears") + " …"
                        : win.phase === "failed" ? (win.st.error || "") + "  ·  the letter is kept"
                        : "#" + win.st.number + "  opened on " + (win.st.repo || "ears") + " just now"
                    elide: Text.ElideRight
                    color: win.phase === "failed" ? Theme.bad : Theme.muted
                    font.family: Theme.fontMono; font.pixelSize: Theme.sizeBody
                }
                Rectangle {
                    x: 56; y: 72
                    width: issueKind.implicitWidth + 18; height: 22; radius: 11
                    color: win.kind === "bug" ? Qt.rgba(248 / 255, 113 / 255, 113 / 255, 0.16) : win.greenTint
                    border.width: 1; border.color: win.kind === "bug" ? Theme.bad : win.green
                    Text { id: issueKind; anchors.centerIn: parent; text: win.kind
                        color: win.kind === "bug" ? Theme.bad : win.green
                        font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption }
                }
                Text {
                    anchors { right: parent.right; bottom: parent.bottom; rightMargin: 14; bottomMargin: 12 }
                    visible: win.issued
                    text: (win.st.url || "").replace("https://", "")
                    color: Theme.faint; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption
                }
            }

            // ------------------------------------------------ the agent
            Item {
                id: home
                x: 24; y: 210; width: card.width - 48; height: 260
                opacity: win.issued || win.phase === "unread" ? 1 : 0
                Behavior on opacity { NumberAnimation { duration: 400 } }

                Text {
                    x: 0; y: 0
                    visible: win.agent !== null || win.phase === "no-agent"
                    text: win.agent ? "EARS AGENT AT HOME" : "NO EARS AGENT HOME"
                    color: Theme.muted; font.family: Theme.fontMono
                    font.pixelSize: Theme.sizeEyebrow; font.letterSpacing: 2
                }
                Text {
                    visible: !win.agent && win.phase === "no-agent"
                    y: 30; width: parent.width; wrapMode: Text.Wrap
                    text: "Nobody in ~/ht/ears right now. The issue waits on GitHub."
                    color: Theme.faint; font.family: Theme.fontMono; font.pixelSize: Theme.sizeBody
                }

                // the avatar, ringed by its state
                Item {
                    id: who
                    visible: win.agent !== null
                    x: parent.width - 150; y: 40
                    width: 112; height: 112
                    readonly property color tone: win.phase === "reading" ? win.green
                        : win.agentBusy ? win.purple : Theme.cyan
                    Rectangle {
                        anchors.fill: parent; radius: width / 2
                        color: win.phase === "reading" ? win.greenTint : "transparent"
                        border.width: 3
                        border.color: who.agent && win.agentBusy ? Qt.rgba(1, 1, 1, 0.08) : who.tone
                        Behavior on color { ColorAnimation { duration: 500 } }
                    }
                    property var agent: win.agent
                    // busy: an arc that runs while it works on its own thing
                    Canvas {
                        id: arc
                        anchors.fill: parent
                        visible: win.agentBusy
                        onPaint: {
                            const g = getContext("2d");
                            g.reset();
                            g.lineWidth = 4; g.lineCap = "round";
                            g.strokeStyle = win.purple;
                            g.beginPath(); g.arc(width / 2, height / 2, width / 2 - 2, 0, Math.PI * 0.6); g.stroke();
                            g.strokeStyle = win.green;
                            g.beginPath(); g.arc(width / 2, height / 2, width / 2 - 2, Math.PI, Math.PI * 1.35); g.stroke();
                        }
                        RotationAnimator on rotation { from: 0; to: 360; duration: 1600; loops: Animation.Infinite; running: arc.visible }
                    }
                    Rectangle {
                        anchors.centerIn: parent
                        width: 84; height: 84; radius: 42
                        color: Theme.bg
                        clip: true
                        Image {
                            anchors.centerIn: parent
                            width: 60; height: 60
                            visible: !!(win.agent && win.agent.avatar)
                            source: win.agent && win.agent.avatar ? "file://" + win.agent.avatar : ""
                            smooth: false
                            fillMode: Image.PreserveAspectFit
                        }
                        Text {
                            anchors.centerIn: parent
                            visible: !(win.agent && win.agent.avatar)
                            text: win.agent ? win.agent.initials : ""
                            color: Theme.ink; font.family: Theme.fontMono; font.pixelSize: 28; font.bold: true
                        }
                    }
                    // the inbox: the issue waiting while the agent is busy
                    Rectangle {
                        id: inbox
                        visible: win.phase === "queued" || win.phase === "unread"
                        x: -34; y: 74; width: 30; height: 22; radius: 4
                        color: win.purpleTint; border.width: 1.5; border.color: win.purple
                        Text { anchors.centerIn: parent; text: "#"; color: win.purple
                            font.family: Theme.fontMono; font.pixelSize: 12; font.bold: true }
                        SequentialAnimation on opacity {
                            running: inbox.visible; loops: Animation.Infinite
                            NumberAnimation { to: 0.35; duration: 700; easing.type: Easing.InOutSine }
                            NumberAnimation { to: 1; duration: 700; easing.type: Easing.InOutSine }
                            onRunningChanged: if (!running) inbox.opacity = 1
                        }
                    }
                }
                Text {
                    visible: win.agent !== null
                    anchors { horizontalCenter: who.horizontalCenter; top: who.bottom; topMargin: 8 }
                    text: win.agent ? win.agent.name : ""
                    color: Theme.ink; font.family: Theme.fontMono; font.pixelSize: Theme.sizeTitle
                }
                Text {
                    visible: win.agent !== null
                    anchors { horizontalCenter: who.horizontalCenter; top: who.bottom; topMargin: 28 }
                    text: {
                        if (!win.agent) return "";
                        switch (win.phase) {
                        case "notifying": return win.agentBusy ? "busy" : "idle";
                        case "queued": return "busy · queued";
                        case "unread": return "busy · still queued";
                        case "delivered": return "idle · nudged";
                        case "reading": return "reading #" + win.st.number;
                        }
                        return win.agent.status;
                    }
                    color: win.phase === "reading" ? win.green : win.agentBusy ? win.purple : Theme.cyan
                    font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption
                }

                // the explanation on the left
                Text {
                    visible: win.agent !== null
                    x: 0; y: 46; width: parent.width - 190
                    wrapMode: Text.Wrap
                    lineHeight: 1.3
                    color: Theme.ink2; font.family: Theme.fontMono; font.pixelSize: Theme.sizeBody
                    text: {
                        if (!win.agent) return "";
                        const n = "#" + win.st.number;
                        switch (win.phase) {
                        case "notifying": return "Sending " + n + " to " + win.agent.name + " …";
                        case "queued": return win.agent.name + " is busy with its own work. " + n + " waits in its inbox and is read when it finishes.";
                        case "unread": return win.agent.name + " is still busy. " + n + " stays in its inbox.";
                        case "delivered": return win.agent.name + " was idle and got " + n + ".";
                        case "reading": return win.agent.name + " picked up " + n + " and is looking at it.";
                        }
                        return "";
                    }
                }

                // the issue flying to the agent
                Rectangle {
                    id: flyer
                    width: 46; height: 30; radius: 5
                    color: win.purpleTint; border.width: 1.5; border.color: win.green
                    Text { anchors.centerIn: parent; text: "#" + (win.st.number || ""); color: win.green
                        font.family: Theme.fontMono; font.pixelSize: 11; font.bold: true }
                    x: 0; y: -60; opacity: 0
                    states: State {
                        name: "flown"; when: win.toAgent
                        PropertyChanges { target: flyer; x: who.x + who.width / 2 - 23; y: who.y + who.height / 2 - 15; opacity: 0 }
                    }
                    transitions: Transition {
                        to: "flown"
                        SequentialAnimation {
                            PropertyAction { target: flyer; property: "opacity"; value: 1 }
                            ParallelAnimation {
                                NumberAnimation { target: flyer; property: "x"; duration: 900; easing.type: Easing.InOutQuad }
                                NumberAnimation { target: flyer; property: "y"; duration: 900; easing.type: Easing.OutBack }
                            }
                            NumberAnimation { target: flyer; property: "opacity"; to: 0; duration: 200 }
                        }
                    }
                }
            }

            // ------------------------------------------------ hints
            Text {
                anchors { left: parent.left; bottom: parent.bottom; leftMargin: 24; bottomMargin: 14 }
                visible: win.drafting
                text: "send · done · file it   to file      cancel   to drop      scratch that   to undo"
                color: Theme.faint; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption
            }
            Text {
                anchors.centerIn: parent
                visible: win.phase === "cancelled" || win.phase === "left"
                text: win.phase === "left" ? "" : "discarded"
                color: Theme.muted; font.family: Theme.fontMono; font.pixelSize: 20
            }
        }

        // a caret that blinks only for a while after the last word
        QtObject {
            id: caret
            property bool on: true
            property int left: 0
            function wake() { left = 16; on = true; blink.restart(); }
        }
        Timer {
            id: blink
            interval: 530; repeat: true
            running: win.drafting && caret.left > 0
            onTriggered: { caret.on = !caret.on; caret.left -= 1; if (caret.left <= 0) caret.on = true; }
        }
        Component.onCompleted: caret.wake()
        Connections { target: win; function onStChanged() { caret.wake(); } }
        Timer { interval: 3600 * 1000; running: true; onTriggered: Qt.quit() }
    }
}
