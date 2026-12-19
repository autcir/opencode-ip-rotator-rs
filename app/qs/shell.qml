import QtQuick
import Quickshell
import qs.Commons
import qs.Commons as Commons

// Standalone window rendering the same PanelContent.qml used by the bar
// popup. Run it with `quickshell -p <this directory>`:
//   - plain: a window showing demo data;
//   - IP_ROTATOR_PREVIEW_OUT=file.png IP_ROTATOR_LANG=en: renders the panel
//     once, saves a screenshot to the file and quits. Used to build the
//     marketplace preview image.
//   - IP_ROTATOR_PREVIEW_STATE=online|offline|rotating: picks the demo state.
ShellRoot {
  Window {
    id: win
    visible: true
    title: "IP Rotator"
    color: Commons.Color.background

    readonly property string outPath: Quickshell.env("IP_ROTATOR_PREVIEW_OUT") || ""
    readonly property string previewState: Quickshell.env("IP_ROTATOR_PREVIEW_STATE") || "online"
    readonly property int frame: 24

    readonly property var demo: {
      var base = ({
        reachable: true,
        rotating: false,
        ip: "2a09:bac1:3a40::1f7",
        warpIp: "2a09:bac1:3a40::1f7",
        flag: "🇩🇪",
        city: "Frankfurt",
        country: "Germany",
        countryCode: "DE",
        rotations: 7,
        quotaHits: 9,
        tokens: 41230,
        threshold: 85000,
        budget: 2230000,
        totalRequests: 1482,
        successfulRequests: 1391,
        rateLimitedRequests: 63,
        failedRequests: 28,
        modelsCount: 5,
        uptimeSeconds: 136800,
        rotatorStatus: "online",
        modelUsage: [
          { id: "big-pickle", tokens: 1642860, requests: 812 },
          { id: "gpt-5-nano", tokens: 1013570, requests: 401 },
          { id: "kimi-k2-free", tokens: 661300, requests: 269 },
          { id: "glm-4.5-air-free", tokens: 122040, requests: 98 },
          { id: "gpt-5-mini", tokens: 41290, requests: 17 }
        ],
        recentIps: [
          { ip: "2a09:bac1:3a40::1f7", flag: "🇩🇪", city: "Frankfurt", country: "Germany", timestamp: "22:41:08" },
          { ip: "2a09:bac1:5a9::3a9:6", flag: "🇳🇱", city: "Amsterdam", country: "Netherlands", timestamp: "21:58:44" },
          { ip: "2a09:bac2:1120::d8:1fa", flag: "🇫🇷", city: "Paris", country: "France", timestamp: "20:17:12" },
          { ip: "2a09:bac6:878::3a9:6", flag: "🇬🇧", city: "London", country: "United Kingdom", timestamp: "18:52:30" }
        ]
      })
      if (win.previewState === "offline") {
        return Object.assign({}, base, {
          reachable: false,
          ip: "",
          warpIp: "",
          flag: "🌐",
          city: "",
          country: "",
          countryCode: "",
          rotations: 0,
          quotaHits: 0,
          tokens: 0,
          threshold: 0,
          budget: 0,
          totalRequests: 0,
          successfulRequests: 0,
          rateLimitedRequests: 0,
          failedRequests: 0,
          modelsCount: 0,
          uptimeSeconds: 0,
          rotatorStatus: "",
          modelUsage: [],
          recentIps: []
        })
      }
      if (win.previewState === "rotating") {
        return Object.assign({}, base, { rotating: true })
      }
      return base
    }

    readonly property int cardW: panel.implicitWidth + 36
    readonly property int cardH: panel.implicitHeight + 32

    width: cardW + frame * 2
    height: cardH + frame * 2

    Rectangle {
      id: card
      x: win.frame
      y: win.frame
      width: win.cardW
      height: win.cardH
      radius: Style.cornerRadius
      color: Commons.Color.popups.background
      border.width: 1
      border.color: Commons.Util.alpha(Commons.Color.popups.border, 0.55)

      PanelContent {
        id: panel
        x: 18
        y: 16
        reachable: win.demo.reachable
        rotating: win.demo.rotating
        ip: win.demo.ip
        warpIp: win.demo.warpIp
        flag: win.demo.flag
        city: win.demo.city
        country: win.demo.country
        countryCode: win.demo.countryCode
        rotations: win.demo.rotations
        quotaHits: win.demo.quotaHits
        tokens: win.demo.tokens
        threshold: win.demo.threshold
        budget: win.demo.budget
        totalRequests: win.demo.totalRequests
        successfulRequests: win.demo.successfulRequests
        rateLimitedRequests: win.demo.rateLimitedRequests
        failedRequests: win.demo.failedRequests
        modelsCount: win.demo.modelsCount
        uptimeSeconds: win.demo.uptimeSeconds
        rotatorStatus: win.demo.rotatorStatus
        modelUsage: win.demo.modelUsage
        recentIps: win.demo.recentIps
        fontFamily: Style.font.family
        // Quickshell's -p root is app/qs: build an absolute file path that
        // climbs to the plugin's i18n/ folder next to shell.qml's parent.
        i18nDirectory: String(Qt.resolvedUrl(".")).replace(/\/+$/, "") + "/../../i18n"
      }
    }

    // Offscreen capture mode: wait for the layout to settle, then save.
    Timer {
      interval: 1500
      running: win.outPath !== ""
      repeat: false
      onTriggered: {
        win.contentItem.grabToImage(function(res) {
          var ok = res.saveToFile(win.outPath)
          console.log("preview saved", ok, win.outPath)
          Qt.quit()
        })
      }
    }
  }
}