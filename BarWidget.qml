import QtQuick
import Quickshell
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "app/qs" as Shared

// IP Rotator bar widget. The icon shows the local opencode-ip-rotator proxy
// state; hovering shows the verified reference IP and rotation count; a click
// opens the panel (PanelContent.qml -- the same QML used for the popup), a
// right click forces a fresh WARP identity, a middle click opens the live
// dashboard. State plumbing lives in StatusPoller.qml.
BarWidget {
  id: root
  moduleName: "io.github.autcir.ip-rotator"

  property bool popupOpen: false

  readonly property string fontFamily: bar ? bar.fontFamily : Style.font.family

  // Settings are validated before they can reach curl: only an http(s) base
  // URL without path or query is accepted, and the token is stripped of newlines.
  readonly property string proxyBase: cleanBase(setting("proxyUrl", "http://127.0.0.1:8000"), "http://127.0.0.1:8000")
  readonly property string adminBase: cleanBase(setting("adminUrl", "http://127.0.0.1:8001"), "http://127.0.0.1:8001")
  readonly property string adminToken: String(setting("token", "") || "").replace(/[\r\n]/g, "")
  readonly property int intervalSeconds: clampInterval(setting("interval", 30))
  readonly property string dashboardUrl: proxyBase + "/dashboard"

  function cleanBase(value, fallback) {
    var v = String(value || "").trim().replace(/\/+$/, "")
    return /^https?:\/\/[A-Za-z0-9.:\-\[\]]+$/.test(v) ? v : fallback
  }

  function clampInterval(value) {
    var n = Number(value)
    if (!isFinite(n) || n < 5) return 30
    return Math.min(600, Math.floor(n))
  }

  function safeNotifyText(value) {
    return String(value == null ? "" : value)
      .replace(/[\u0027\u0022\\`$]/g, "")
      .replace(/[\r\n]/g, " ")
      .slice(0, 160)
  }

  // Popout contract the bar expects on the widget root (requestPopout closes
  // the previous panel through close(); shell.summon/toggle route via
  // open/close/opened).
  readonly property bool opened: popupOpen
  function open() { popupOpen = true }
  function close() { popupOpen = false }
  function togglePanel() { popupOpen = !popupOpen }

  // BarIconButton swaps its slot for the bar thickness on vertical bars; pin
  // the root to the same cross-axis size so left/right bars never clip it.
  implicitWidth: vertical ? barSize : button.implicitWidth
  implicitHeight: vertical ? button.implicitHeight : barSize

  function run(cmd, close) {
    if (!root.bar) return
    root.bar.run(cmd)
    poller.refreshSoon()
    if (close) root.popupOpen = false
  }

  function notify(message) {
    if (!root.bar) return
    root.bar.run("omarchy-notification-send 'IP Rotator' '" + safeNotifyText(message) + "'")
  }

  Commons.Translations {
    id: strings
    directory: Qt.resolvedUrl("i18n")
  }

  Shared.StatusPoller {
    id: poller
    statsUrl: root.proxyBase + "/dashboard/stats"
    rotateUrl: root.adminBase + "/rotate"
    token: root.adminToken
    intervalSeconds: root.intervalSeconds
    live: root.popupOpen
    onRotated: function(ok, ip) {
      root.notify(ok ? strings.t("notify.done").arg(ip) : strings.t("notify.failed"))
      poller.refreshSoon()
    }
  }

  onPopupOpenChanged: if (popupOpen) poller.refreshNow()

  readonly property string tooltipText: {
    if (poller.rotating) return strings.t("bar.tooltip.rotating")
    if (!poller.reachable) return strings.t("bar.tooltip.offline")
    var rotations = Commons.I18n.formatNumber(poller.rotations)
    return strings.tn("bar.tooltip.online", poller.rotations).arg(poller.ip || "?").arg(rotations)
  }

  BarIconButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    text: "󰩟"
    active: poller.reachable || poller.rotating
    activeColor: poller.rotating ? Commons.Color.warning : Commons.Color.accent
    tooltipText: root.popupOpen ? "" : root.tooltipText

    onPressed: function(b) {
      if (!root.bar) return
      if (b === Qt.RightButton) {
        poller.rotate()
      } else if (b === Qt.MiddleButton) {
        root.run("xdg-open '" + root.dashboardUrl + "'", false)
      } else {
        root.togglePanel()
      }
    }
  }

  // Click-mode popup: the bar coordinates it with the other panels and a
  // Hyprland focus grab closes it on any click outside the card or the bar.
  PopupCard {
    id: popup
    anchorItem: button
    bar: root.bar
    owner: root
    open: root.popupOpen
    contentWidth: popup.fittedContentWidth(panelContent.implicitWidth + popup.padding * 2
      + Border.left(popup.borderSpec) + Border.right(popup.borderSpec))
    contentHeight: popup.fittedContentHeight(panelContent.implicitHeight)

    Shared.PanelContent {
      id: panelContent
      reachable: poller.reachable
      rotating: poller.rotating
      ip: poller.ip
      warpIp: poller.warpIp
      flag: poller.flag
      city: poller.city
      country: poller.country
      countryCode: poller.countryCode
      rotations: poller.rotations
      quotaHits: poller.quotaHits
      tokens: poller.tokens
      threshold: poller.threshold
      budget: poller.budget
      totalRequests: poller.totalRequests
      successfulRequests: poller.successfulRequests
      rateLimitedRequests: poller.rateLimitedRequests
      failedRequests: poller.failedRequests
      modelsCount: poller.modelsCount
      uptimeSeconds: poller.uptimeSeconds
      rotatorStatus: poller.rotatorStatus
      modelUsage: poller.modelUsage
      recentIps: poller.recentIps
      proxyBase: root.proxyBase
      dashboardUrl: root.dashboardUrl
      fontFamily: root.fontFamily
      i18nDirectory: Qt.resolvedUrl("i18n")
      onRotateRequested: poller.rotate()
      onRefreshRequested: poller.refreshNow()
      onRunRequested: function(cmd, close) { root.run(cmd, close) }
    }
  }
}
