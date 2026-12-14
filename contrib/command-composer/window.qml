// ears command composer: a command-mode command, said into being.
// Started by `ears-compose start`; reads the state it writes
// ($EARS_COMPOSE_STATE, default $XDG_RUNTIME_DIR/ears/compose.json) and the
// live partial from ears' subtitle.json. Click to close.
// Accent: command mode's violet, with green for what is settled.
// AI guesses carry their own amber tag. Nothing animates at rest.
import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Wayland
import Quickshell.Hyprland

ShellRoot {
    PanelWindow {
        id: win
        readonly property string runDir: Quickshell.env("EARS_COMPOSE_RUN") || ((Quickshell.env("XDG_RUNTIME_DIR") || "/tmp") + "/ears")
        readonly property string statePath: Quickshell.env("EARS_COMPOSE_STATE") || runDir + "/compose.json"
        readonly property color violet: "#a78bfa"
        readonly property color green: "#4ade80"
        readonly property color amber: "#fbbf24"

        screen: Quickshell.screens.find(s => s.name === (Quickshell.env("HAIOS_UI_SCREEN") || Hyprland.focusedMonitor?.name)) ?? Quickshell.screens[0]
        WlrLayershell.layer: WlrLayer.Overlay
        WlrLayershell.namespace: "ears-compose"
        WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
        exclusionMode: ExclusionMode.Ignore
        anchors { top: true; right: true }
        margins { top: 70; right: 40 }
        color: "transparent"
        implicitWidth: 600
        implicitHeight: Math.min(body.implicitHeight + 120, 760)

        property var st: ({ state: "composing", phrases: [], steps: [], guesses: [] })
        property string partial: ""
        readonly property string phase: st.state || "composing"
        readonly property bool composing: phase === "composing"
        readonly property string verb: st.verb || "new"

        FileView {
            path: win.statePath
            watchChanges: true
            onFileChanged: reload()
            onLoaded: { try { win.st = JSON.parse(text()); } catch (e) {} win.partial = ""; }
        }
        FileView {
            path: win.runDir + "/subtitle.json"
            watchChanges: true
            onFileChanged: reload()
            onLoaded: {
                let s;
                try { s = JSON.parse(text()); } catch (e) { return; }
                win.partial = (!win.composing || s.final) ? "" : (s.text || "");
            }
        }

        function stepText(s) {
            switch (s.kind) {
            case "keys": return "press  " + String(s.value).split(" ").map(c => c.split("+").join(" + ")).join("  ·  ");
            case "type": return "type  “" + s.value + "”";
            case "wait": return "wait  " + s.value + " s";
            case "open": return "open  " + s.value;
            case "focus": return "focus  " + s.value;
            case "run": return "run  " + (s.value || []).join(" ");
            }
            return s.kind + " " + s.value;
        }

        Rectangle {
            id: card
            anchors.fill: parent
            radius: Theme.radiusCard
            color: "#05090d"
            border.width: Theme.borderThin
            border.color: win.phase === "saved" || win.phase === "deleted" ? win.green
                : (win.phase === "cancelled" ? Theme.off : win.violet)
            Behavior on border.color { ColorAnimation { duration: 400 } }
            MouseArea { anchors.fill: parent; onClicked: Qt.quit() }

            Rectangle {
                anchors { top: parent.top; left: parent.left; right: parent.right; margins: 1 }
                height: 4; radius: 2; color: win.violet
            }
            Row {
                x: 24; y: 18; spacing: 10
                Rectangle { width: 9; height: 9; radius: 5; y: 4; color: win.violet }
                Text {
                    text: ({ "new": "NEW COMMAND", "edit": "EDIT COMMAND", "delete": "DELETE COMMAND", "undo": "UNDO COMMAND CHANGE" })[win.verb]
                          + (win.st.target ? "  ·  " + win.st.target : "") + (win.st.dry ? "  ·  dry run" : "")
                    color: Theme.muted; font.family: Theme.fontMono
                    font.pixelSize: Theme.sizeEyebrow; font.letterSpacing: 2
                }
            }
            Text {
                anchors { right: parent.right; top: parent.top; rightMargin: 22; topMargin: 16 }
                text: ({ composing: "listening", saved: "saved", deleted: "deleted", cancelled: "nothing written",
                         left: "left", undone: "undone", nothing: "nothing to undo" })[win.phase] || win.phase
                color: win.composing ? win.violet : (win.phase === "cancelled" || win.phase === "left" ? Theme.off : win.green)
                font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption
            }

            Column {
                id: body
                x: 24; y: 50
                width: card.width - 48
                spacing: 14

                // ---------------------------------------- when you say
                Column {
                    width: parent.width; spacing: 6
                    Text { text: "WHEN YOU SAY"; color: Theme.faint; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption; font.letterSpacing: 2 }
                    Flow {
                        width: parent.width; spacing: 8
                        Repeater {
                            model: win.st.phrases || []
                            Rectangle {
                                required property var modelData
                                radius: Theme.radiusPill
                                color: Qt.rgba(167 / 255, 139 / 255, 250 / 255, 0.14)
                                border.width: 1; border.color: Qt.rgba(167 / 255, 139 / 255, 250 / 255, 0.45)
                                implicitWidth: ph.implicitWidth + 22; implicitHeight: ph.implicitHeight + 10
                                Text { id: ph; anchors.centerIn: parent; text: "“" + parent.modelData + "”"; color: Theme.ink; font.pixelSize: Theme.sizeTitle + 2 }
                            }
                        }
                        Text {
                            visible: (win.st.phrases || []).length === 0
                            text: win.verb === "new" ? "say what it is called, or what it should do" : "say which command"
                            color: Theme.faint; font.pixelSize: Theme.sizeTitle; font.italic: true
                        }
                    }
                    Text {
                        visible: !!win.st.name
                        text: "name  " + (win.st.name || "")
                        color: Theme.muted; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption
                    }
                }

                // ---------------------------------------- it does
                Column {
                    width: parent.width; spacing: 6
                    Row {
                        spacing: 10
                        Text { text: "IT DOES"; color: Theme.faint; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption; font.letterSpacing: 2 }
                        Rectangle {
                            visible: !!win.st.ai
                            radius: 3; color: Qt.rgba(251 / 255, 191 / 255, 36 / 255, 0.16)
                            border.width: 1; border.color: win.amber
                            implicitWidth: aiTag.implicitWidth + 10; implicitHeight: aiTag.implicitHeight + 2
                            Text { id: aiTag; anchors.centerIn: parent; text: "AI GUESS"; color: win.amber; font.family: Theme.fontMono; font.pixelSize: 10; font.letterSpacing: 1 }
                        }
                    }
                    Repeater {
                        model: win.st.steps || []
                        Row {
                            required property var modelData
                            required property int index
                            spacing: 10
                            Text { text: (index + 1) + "."; color: win.green; font.family: Theme.fontMono; font.pixelSize: Theme.sizeBody; width: 20 }
                            Text { text: win.stepText(modelData); color: Theme.ink; font.family: Theme.fontMono; font.pixelSize: Theme.sizeBody; width: body.width - 30; wrapMode: Text.Wrap }
                        }
                    }
                    Text {
                        visible: (win.st.steps || []).length === 0
                        text: win.verb === "delete" ? "" : "nothing yet: pick a guess, or say  press …,  type …,  open …"
                        color: Theme.faint; font.pixelSize: Theme.sizeBody; font.italic: true
                    }
                }

                // ---------------------------------------- guesses
                Column {
                    width: parent.width; spacing: 6
                    visible: win.composing && ((win.st.guesses || []).length > 0 || !!win.st.thinking)
                    Row {
                        spacing: 10
                        Text { text: "GUESSES  ·  say a number"; color: Theme.faint; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption; font.letterSpacing: 2 }
                        Text { visible: !!win.st.thinking; text: "thinking…"; color: win.violet; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption }
                    }
                    Repeater {
                        model: win.st.guesses || []
                        Rectangle {
                            required property var modelData
                            required property int index
                            readonly property bool ai: modelData.source === "AI guess"
                            width: body.width; height: gcol.implicitHeight + 12; radius: Theme.radiusSmall
                            color: index === 0 ? Qt.rgba(167 / 255, 139 / 255, 250 / 255, 0.10) : "transparent"
                            border.width: ai ? 1 : 0; border.color: win.amber
                            Row {
                                x: 8; y: 6; spacing: 12
                                Text { text: String(index + 1); color: win.violet; font.family: Theme.fontMono; font.pixelSize: Theme.sizeTitle + 2; font.bold: true; width: 16 }
                                Column {
                                    id: gcol; spacing: 2; width: body.width - 52
                                    Text { text: modelData.label; color: Theme.ink; font.pixelSize: Theme.sizeBody; width: parent.width; elide: Text.ElideRight }
                                    Text {
                                        text: (ai ? "AI GUESS  ·  check it  ·  " : modelData.source + "  ·  ") + (modelData.steps || []).map(s => win.stepText(s)).join("  →  ")
                                        color: ai ? win.amber : Theme.faint; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption
                                        width: parent.width; elide: Text.ElideRight
                                    }
                                }
                            }
                        }
                    }
                }

                // ---------------------------------------- what was heard, what happened
                Text {
                    width: parent.width; wrapMode: Text.Wrap
                    visible: text !== ""
                    text: win.partial !== "" ? win.partial + " ▍" : ""
                    color: win.violet; font.pixelSize: Theme.sizeTitle
                }
                Text {
                    width: parent.width; wrapMode: Text.Wrap
                    visible: !!win.st.message
                    text: win.st.message || ""
                    color: /^not saved|no command like|cannot/.test(win.st.message || "") ? Theme.bad : Theme.ink2
                    font.pixelSize: Theme.sizeBody
                }
                Rectangle { width: parent.width; height: 1; color: Qt.rgba(1, 1, 1, 0.08) }
                Text {
                    width: parent.width; wrapMode: Text.Wrap
                    text: win.verb === "delete" ? "yes · cancel"
                        : "one · two …  pick     press … then type …     when I say …     call it …     remove step     scratch that     try it     save     cancel"
                    color: Theme.faint; font.family: Theme.fontMono; font.pixelSize: Theme.sizeCaption
                }
            }
        }
    }
}
