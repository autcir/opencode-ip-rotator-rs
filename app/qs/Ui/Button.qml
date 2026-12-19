import QtQuick
import qs.Commons
import qs.Commons as Commons

// Standalone shim for qs.Ui.Button (the subset used by PanelContent).
Rectangle {
  id: root
  property string text: ""
  property string iconText: ""
  property string tooltipText: ""
  property bool bordered: false
  property bool selected: false
  property color foreground: Commons.Color.foreground
  property color accent: Commons.Color.accent
  property string fontFamily: Style.font.family
  property real fontSize: Style.font.body
  property real iconSize: Style.font.icon
  signal clicked()

  radius: Style.cornerRadius
  implicitWidth: row.implicitWidth + 22
  implicitHeight: row.implicitHeight + 13
  color: mouse.pressed ? Commons.Util.alpha(accent, 0.25)
    : mouse.containsMouse ? Commons.Util.alpha(accent, 0.12)
    : selected ? Commons.Util.alpha(accent, 0.18) : "transparent"
  border.width: bordered ? 1 : 0
  border.color: Commons.Util.alpha(foreground, 0.4)

  Row {
    id: row
    anchors.centerIn: parent
    spacing: 6
    Text {
      visible: root.iconText !== ""
      anchors.verticalCenter: parent.verticalCenter
      text: root.iconText
      color: root.foreground
      font.family: root.fontFamily
      font.pixelSize: root.iconSize
    }
    Text {
      visible: root.text !== ""
      anchors.verticalCenter: parent.verticalCenter
      text: root.text
      color: root.foreground
      font.family: root.fontFamily
      font.pixelSize: root.fontSize
    }
  }

  MouseArea {
    id: mouse
    anchors.fill: parent
    hoverEnabled: true
    cursorShape: root.enabled ? Qt.PointingHandCursor : Qt.ArrowCursor
    onClicked: root.clicked()
  }
}