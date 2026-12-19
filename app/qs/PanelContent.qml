import QtQuick
import qs.Commons
import qs.Commons as Commons
import qs.Ui

// IP Rotator panel: the same QML rendered by the bar popup (BarWidget.qml)
// and by the standalone preview window (app/qs/shell.qml). State is passed in
// as properties; actions are emitted as signals. Numbers and strings arrive
// already validated by StatusPoller.
Item {
  id: panel

  property bool reachable: false
  property bool rotating: false
  property string ip: ""
  property string warpIp: ""
  property string flag: "🌐"
  property string city: ""
  property string country: ""
  property string countryCode: ""
  property int rotations: 0
  property int quotaHits: 0
  property real tokens: 0
  property real threshold: 0
  property real budget: 0
  property int totalRequests: 0
  property int successfulRequests: 0
  property int rateLimitedRequests: 0
  property int failedRequests: 0
  property int modelsCount: 0
  property real uptimeSeconds: 0
  property string rotatorStatus: ""
  property var modelUsage: []
  property var recentIps: []
  property string proxyBase: "http://127.0.0.1:8000"
  property string dashboardUrl: "http://127.0.0.1:8000/dashboard"
  property string fontFamily: Style.font.family
  property string i18nDirectory: Qt.resolvedUrl("../../i18n")

  signal rotateRequested()
  signal refreshRequested()
  signal runRequested(string cmd, bool close)

  Commons.Translations {
    id: tr
    directory: panel.i18nDirectory
  }

  // --- palette -------------------------------------------------------------

  readonly property color fg: Commons.Color.popups.text
  readonly property color accent: Commons.Color.accent
  readonly property color warn: Commons.Color.warning
  readonly property color urgent: Commons.Color.urgent
  readonly property color onlineColor: rotating ? Commons.Color.warning : reachable ? Commons.Color.accent : Commons.Color.urgent
  readonly property color dim: Qt.darker(panel.fg, 1.5)
  readonly property color dimmer: Qt.darker(panel.fg, 1.8)

  // --- state ---------------------------------------------------------------

  readonly property string stateKey: panel.rotating ? "state.rotating"
    : panel.reachable ? "state.online" : "state.offline"
  readonly property string stateText: tr.t(panel.stateKey)

  // tokens against the learned auto-rotate threshold, clamped to 0..1.
  readonly property real quotaFraction: panel.threshold > 0
    ? Math.min(1, Math.max(0, panel.tokens / panel.threshold)) : 0
  readonly property color quotaColor: panel.quotaFraction >= 1 ? panel.urgent
    : panel.quotaFraction >= 0.85 ? panel.warn : panel.accent

  readonly property string locationLine: panel.reachable
    ? (panel.flag + " " + [panel.city, panel.country].filter(function(s) { return s !== "" }).join(", "))
    : tr.t("value.na")

  // --- transient copy feedback ---------------------------------------------

  property bool copied: false
  Timer { id: copyTimer; interval: 1600; onTriggered: panel.copied = false }

  function copyIp() {
    if (panel.ip === "") return
    panel.runRequested("wl-copy '" + panel.ip + "'", false)
    panel.copied = true
    copyTimer.restart()
  }

  // --- formatting ----------------------------------------------------------

  function fmtInt(n) {
    return String(Math.round(Number(n) || 0)).replace(/\B(?=(\d{3})+(?!\d))/g, ",")
  }

  function fmtCompact(n) {
    var v = Number(n) || 0
    if (v >= 1e9) return (v / 1e9).toFixed(1).replace(/\.0$/, "") + "B"
    if (v >= 1e6) return (v / 1e6).toFixed(1).replace(/\.0$/, "") + "M"
    if (v >= 1e3) return (v / 1e3).toFixed(1).replace(/\.0$/, "") + "K"
    return panel.fmtInt(v)
  }

  function fmtUptime(s) {
    var t = Math.max(0, Math.floor(Number(s) || 0))
    var d = Math.floor(t / 86400)
    var h = Math.floor((t % 86400) / 3600)
    var m = Math.floor((t % 3600) / 60)
    if (d > 0) return d + "d " + h + "h"
    if (h > 0) return h + "h " + m + "m"
    return m + "m"
  }

  // --- building blocks ------------------------------------------------------

  component SectionCard: Rectangle {
    id: sc
    property string title: ""
    property string meta: ""
    property color metaColor: panel.dim
    property color tint: panel.accent
    property int pad: Style.space(12)
    property int bodySpacing: Style.space(6)
    default property alias body: bodyCol.data

    radius: Style.cornerRadius + 4
    color: Commons.Util.alpha(panel.fg, 0.03)
    border.width: 1
    border.color: Commons.Util.alpha(sc.tint, 0.22)
    implicitHeight: bodyCol.y + bodyCol.implicitHeight + pad

    Rectangle {
      x: 0
      y: sc.pad + Style.space(2)
      width: Style.space(3)
      height: header.implicitHeight - Style.space(4)
      radius: 2
      color: sc.tint
    }

    Item {
      id: header
      x: sc.pad
      y: sc.pad
      width: sc.width - sc.pad * 2
      implicitHeight: Math.max(titleText.implicitHeight, metaText.implicitHeight)
      Text {
        textFormat: Text.PlainText
        id: titleText
        anchors.left: parent.left
        anchors.verticalCenter: parent.verticalCenter
        width: Math.max(0, parent.width - (metaText.visible ? metaText.implicitWidth + Style.space(12) : 0))
        elide: Text.ElideRight
        text: sc.title
        color: sc.tint
        font.family: panel.fontFamily
        font.pixelSize: Style.font.caption
        font.letterSpacing: 1
        font.bold: true
      }
      Text {
        textFormat: Text.PlainText
        id: metaText
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        text: sc.meta
        visible: sc.meta !== ""
        color: sc.metaColor
        font.family: panel.fontFamily
        font.pixelSize: Style.font.caption
        font.letterSpacing: 1
      }
    }

    Column {
      id: bodyCol
      x: sc.pad
      y: header.y + header.implicitHeight + Style.space(8)
      width: sc.width - sc.pad * 2
      spacing: sc.bodySpacing
    }
  }

  component Chip: Rectangle {
    id: chip
    property string label: ""
    property string value: ""
    property color tint: panel.fg
    visible: value !== ""
    implicitWidth: chipRow.implicitWidth + Style.space(14)
    implicitHeight: chipRow.implicitHeight + Style.space(6)
    radius: Style.cornerRadius > 0 ? height / 2 : 0
    color: Commons.Util.alpha(panel.fg, 0.04)
    border.width: 1
    border.color: Commons.Util.alpha(panel.fg, 0.10)
    Row {
      id: chipRow
      anchors.centerIn: parent
      spacing: Style.space(6)
      Text {
        textFormat: Text.PlainText
        text: chip.label
        color: panel.dim
        font.family: panel.fontFamily
        font.pixelSize: Style.font.caption
        font.letterSpacing: 1
      }
      Text {
        textFormat: Text.PlainText
        text: chip.value
        color: chip.tint
        font.family: panel.fontFamily
        font.pixelSize: Style.font.caption
        font.bold: true
      }
    }
  }

  // "label ......... value" pair used inside the cards.
  component StatRow: Item {
    id: row
    property string label: ""
    property string value: ""
    property color valueColor: panel.fg
    property int labelWidth: Math.round(width * 0.55)
    implicitHeight: labelText.implicitHeight
    Text {
      textFormat: Text.PlainText
      id: labelText
      width: row.labelWidth
      text: row.label
      elide: Text.ElideRight
      color: panel.dim
      font.family: panel.fontFamily
      font.pixelSize: Style.font.bodySmall
    }
    Text {
      textFormat: Text.PlainText
      anchors.left: labelText.right
      anchors.right: parent.right
      anchors.verticalCenter: parent.verticalCenter
      text: row.value
      horizontalAlignment: Text.AlignRight
      elide: Text.ElideLeft
      color: row.valueColor
      font.family: panel.fontFamily
      font.pixelSize: Style.font.bodySmall
      font.bold: true
    }
  }

  component FooterAction: PanelActionButton {
    foreground: panel.fg
    fontFamily: panel.fontFamily
    fontSize: Style.font.iconLarge
    size: Style.space(34)
    bordered: true
  }

  // --- layout ---------------------------------------------------------------

  readonly property int contentW: Style.space(640)

  implicitWidth: contentW
  implicitHeight: content.implicitHeight

  Column {
    id: content
    width: panel.contentW
    spacing: Style.space(12)

    // ---- Hero: icon, name, state dot; rotate action on the right.
    Item {
      width: parent.width
      height: heroLabels.implicitHeight + Style.space(6)

      Text {
        textFormat: Text.PlainText
        id: heroIcon
        anchors.left: parent.left
        anchors.verticalCenter: parent.verticalCenter
        text: panel.rotating ? "󰓦" : panel.reachable ? "󰩟" : "󰒎"
        color: panel.onlineColor
        font.family: panel.fontFamily
        font.pixelSize: Style.font.displayLarge + Style.space(10)
      }

      Column {
        id: heroLabels
        anchors.left: heroIcon.right
        anchors.leftMargin: Style.space(14)
        anchors.right: heroTrailing.left
        anchors.rightMargin: Style.space(12)
        anchors.verticalCenter: parent.verticalCenter
        spacing: Style.space(3)

        Text {
          textFormat: Text.PlainText
          text: tr.t("panel.title")
          color: panel.fg
          font.family: panel.fontFamily
          font.pixelSize: Style.font.heading
          font.bold: true
        }
        Row {
          spacing: Style.space(7)
          width: parent.width
          Rectangle {
            id: stateDot
            width: Style.space(8)
            height: width
            radius: width / 2
            anchors.verticalCenter: parent.verticalCenter
            color: panel.onlineColor
            opacity: panel.rotating ? 1.0 : (panel.reachable ? 1.0 : 0.45)
            SequentialAnimation on opacity {
              running: panel.rotating
              loops: Animation.Infinite
              NumberAnimation { to: 0.25; duration: 450 }
              NumberAnimation { to: 1.0; duration: 450 }
            }
          }
          Text {
            textFormat: Text.PlainText
            width: parent.width - stateDot.width - parent.spacing
            text: panel.stateText
            elide: Text.ElideRight
            color: panel.fg
            opacity: 0.85
            font.family: panel.fontFamily
            font.pixelSize: Style.font.bodySmall
          }
        }
      }

      Item {
        id: heroTrailing
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        width: rotateBtn.implicitWidth
        height: rotateBtn.implicitHeight

        Button {
          id: rotateBtn
          text: panel.rotating ? tr.t("btn.rotating") : tr.t("btn.rotate")
          iconText: "󰓡"
          bordered: true
          selected: panel.rotating
          enabled: panel.reachable && !panel.rotating
          opacity: enabled ? 1.0 : 0.45
          foreground: panel.rotating ? Commons.Color.warning : panel.accent
          accent: panel.accent
          fontFamily: panel.fontFamily
          fontSize: Style.font.bodySmall
          tooltipText: tr.t("tip.rotate")
          onClicked: if (enabled) panel.rotateRequested()
        }
      }
    }

    // ---- Chips: what the rotator is running with right now.
    Flow {
      visible: panel.reachable
      width: parent.width
      spacing: Style.space(6)
      Chip { label: tr.t("chip.verifiedIp"); value: panel.ip; tint: panel.accent }
      Chip { label: tr.t("chip.warpIp"); value: panel.warpIp; tint: panel.fg }
      Chip { label: tr.t("chip.location"); value: panel.locationLine; tint: panel.fg }
      Chip { label: tr.t("chip.rotator"); value: panel.rotatorStatus; tint: panel.accent }
      Chip { label: tr.t("chip.rotations"); value: panel.fmtInt(panel.rotations); tint: panel.fg }
      Chip { label: tr.t("chip.quotaHits"); value: panel.fmtInt(panel.quotaHits); tint: panel.quotaHits > 0 ? panel.warn : panel.fg }
      Chip { label: tr.t("chip.models"); value: panel.fmtInt(panel.modelsCount); tint: panel.fg }
    }

    // ---- Identity.
    SectionCard {
      width: parent.width
      title: tr.t("section.identity")
      tint: panel.accent

      StatRow {
        width: parent.width
        label: tr.t("row.verifiedIp")
        value: panel.ip === "" ? tr.t("value.na") : panel.ip
        valueColor: panel.accent
      }
      StatRow {
        width: parent.width
        label: tr.t("row.warpIp")
        value: panel.warpIp === "" ? tr.t("value.na") : panel.warpIp
      }
      StatRow {
        width: parent.width
        label: tr.t("row.location")
        value: panel.locationLine
      }
      StatRow {
        width: parent.width
        label: tr.t("row.lastRotation")
        value: panel.recentIps.length > 0 ? panel.recentIps[0].timestamp : tr.t("value.na")
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: panel.copied
        text: tr.t("copy.done") + " ✓"
        color: panel.accent
        font.family: panel.fontFamily
        font.pixelSize: Style.font.caption
      }
    }

    // ---- Usage: quota progress plus request counters.
    SectionCard {
      width: parent.width
      title: tr.t("section.usage")
      tint: panel.quotaColor
      meta: panel.threshold > 0 ? panel.fmtCompact(panel.tokens) + " / " + panel.fmtCompact(panel.threshold) : ""
      metaColor: panel.quotaColor

      // Token progress bar against the learned threshold.
      Item {
        width: parent.width
        height: Style.space(8)
        visible: panel.threshold > 0
        Rectangle {
          anchors.fill: parent
          radius: height / 2
          color: Commons.Util.alpha(panel.fg, 0.08)
        }
        Rectangle {
          width: Math.max(height, parent.width * panel.quotaFraction)
          height: parent.height
          radius: height / 2
          color: panel.quotaColor
          Behavior on width { NumberAnimation { duration: 300; easing.type: Easing.OutCubic } }
        }
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: panel.threshold <= 0
        text: tr.t("row.threshold") + ": " + tr.t("value.na")
        color: panel.dim
        font.family: panel.fontFamily
        font.pixelSize: Style.font.bodySmall
      }

      Row {
        width: parent.width
        spacing: Style.space(16)
        StatRow {
          width: Math.floor((parent.width - parent.spacing) / 2)
          label: tr.t("row.requests")
          value: panel.fmtInt(panel.totalRequests)
        }
        StatRow {
          width: Math.floor((parent.width - parent.spacing) / 2)
          label: tr.t("row.successful")
          value: panel.fmtInt(panel.successfulRequests)
        }
      }
      Row {
        width: parent.width
        spacing: Style.space(16)
        StatRow {
          width: Math.floor((parent.width - parent.spacing) / 2)
          label: tr.t("row.rateLimited")
          value: panel.fmtInt(panel.rateLimitedRequests)
          valueColor: panel.rateLimitedRequests > 0 ? panel.warn : panel.fg
        }
        StatRow {
          width: Math.floor((parent.width - parent.spacing) / 2)
          label: tr.t("row.failed")
          value: panel.fmtInt(panel.failedRequests)
          valueColor: panel.failedRequests > 0 ? panel.urgent : panel.fg
        }
      }
      Row {
        width: parent.width
        spacing: Style.space(16)
        StatRow {
          width: Math.floor((parent.width - parent.spacing) / 2)
          label: tr.t("row.quotaHits")
          value: panel.fmtInt(panel.quotaHits)
        }
        StatRow {
          width: Math.floor((parent.width - parent.spacing) / 2)
          label: tr.t("row.uptime")
          value: panel.fmtUptime(panel.uptimeSeconds)
        }
      }
    }

    // ---- Models: which models consumed tokens on this identity.
    SectionCard {
      width: parent.width
      title: tr.t("section.models")
      tint: panel.fg
      meta: panel.fmtInt(panel.modelsCount)
      metaColor: panel.dim

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: panel.modelUsage.length === 0
        text: tr.t("empty.models")
        color: panel.dim
        font.family: panel.fontFamily
        font.pixelSize: Style.font.bodySmall
      }

      Repeater {
        model: panel.modelUsage
        delegate: Item {
          width: parent ? parent.width : 0
          height: modelRow.implicitHeight
          Row {
            id: modelRow
            width: parent.width
            spacing: Style.space(8)
            Text {
              textFormat: Text.PlainText
              width: Math.max(0, parent.width - modelTokens.implicitWidth - modelRequests.implicitWidth - parent.spacing * 2)
              text: modelData.id
              elide: Text.ElideRight
              color: panel.fg
              font.family: panel.fontFamily
              font.pixelSize: Style.font.bodySmall
            }
            Text {
              textFormat: Text.PlainText
              id: modelTokens
              text: panel.fmtCompact(modelData.tokens) + " tok"
              color: panel.dim
              font.family: panel.fontFamily
              font.pixelSize: Style.font.bodySmall
            }
            Text {
              textFormat: Text.PlainText
              id: modelRequests
              text: panel.fmtInt(modelData.requests) + " req"
              color: panel.dimmer
              font.family: panel.fontFamily
              font.pixelSize: Style.font.bodySmall
            }
          }
        }
      }
    }

    // ---- Recent IPs: where the last rotations went.
    SectionCard {
      width: parent.width
      title: tr.t("section.recentIps")
      tint: panel.fg

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: panel.recentIps.length === 0
        text: tr.t("empty.recentIps")
        color: panel.dim
        font.family: panel.fontFamily
        font.pixelSize: Style.font.bodySmall
      }

      Repeater {
        model: panel.recentIps
        delegate: Item {
          width: parent ? parent.width : 0
          height: ipRow.implicitHeight
          Row {
            id: ipRow
            width: parent.width
            spacing: Style.space(8)
            Text {
              textFormat: Text.PlainText
              text: modelData.flag
              color: panel.fg
              font.family: panel.fontFamily
              font.pixelSize: Style.font.bodySmall
            }
            Text {
              textFormat: Text.PlainText
              text: modelData.ip
              color: panel.fg
              font.family: panel.fontFamily
              font.pixelSize: Style.font.bodySmall
              font.bold: true
            }
            Text {
              textFormat: Text.PlainText
              text: modelData.city + (modelData.country ? ", " + modelData.country : "")
              color: panel.dim
              font.family: panel.fontFamily
              font.pixelSize: Style.font.bodySmall
              elide: Text.ElideRight
            }
            Item { width: 1; height: 1 }
            Text {
              textFormat: Text.PlainText
              text: modelData.timestamp
              color: panel.dimmer
              font.family: panel.fontFamily
              font.pixelSize: Style.font.caption
            }
          }
        }
      }
    }

    PanelSeparator { foreground: panel.fg }

    // ---- Footer: icon actions centered, hint below.
    Column {
      width: parent.width
      spacing: Style.space(8)

      Row {
        anchors.horizontalCenter: parent.horizontalCenter
        spacing: Style.space(10)

        FooterAction {
          iconText: "󰓡"
          enabled: panel.reachable && !panel.rotating
          opacity: enabled ? 1.0 : 0.4
          hoverColor: panel.warn
          tooltipText: tr.t("tip.rotate")
          onClicked: if (enabled) panel.rotateRequested()
        }
        FooterAction {
          iconText: "󰑐"
          enabled: !panel.rotating
          hoverColor: panel.accent
          tooltipText: tr.t("tip.refresh")
          onClicked: panel.refreshRequested()
        }
        FooterAction {
          iconText: "󰖟"
          hoverColor: panel.accent
          tooltipText: tr.t("tip.dashboard")
          onClicked: panel.runRequested("xdg-open '" + panel.dashboardUrl + "'", true)
        }
        FooterAction {
          iconText: "󰆏"
          enabled: panel.ip !== ""
          opacity: enabled ? 1.0 : 0.4
          hoverColor: panel.accent
          tooltipText: tr.t("tip.copyIp")
          onClicked: panel.copyIp()
        }
      }

      Text {
        textFormat: Text.PlainText
        anchors.horizontalCenter: parent.horizontalCenter
        text: tr.t("foot.hint")
        color: panel.dimmer
        font.family: panel.fontFamily
        font.pixelSize: Style.font.caption
      }
    }
  }
}