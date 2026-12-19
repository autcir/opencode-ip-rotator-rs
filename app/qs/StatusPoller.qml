import QtQuick
import Quickshell
import Quickshell.Io

// State for the IP Rotator panel. Polls the local proxy's /dashboard/stats
// and exposes validated, typed values (strings are length-capped and stripped
// of control characters, IPs must look like IPs, numbers are clamped).
// rotate() posts to the admin API to force a fresh WARP identity and emits
// `rotated(ok, ip)` when the request finishes.
Item {
  id: poller

  property string statsUrl: "http://127.0.0.1:8000/dashboard/stats"
  property string rotateUrl: "http://127.0.0.1:8001/rotate"
  property string token: ""
  property int intervalSeconds: 30
  // True while the panel is open: polls faster (3 s) so the numbers stay live.
  property bool live: false

  property bool reachable: false
  property bool rotating: false
  property string lastError: ""
  property real lastUpdated: 0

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

  signal rotated(bool ok, string ip)

  function clampInt(value, min, max) {
    var n = Number(value)
    if (!isFinite(n) || n < min) return min
    return Math.min(max, Math.floor(n))
  }

  function safeNum(value, min, max) {
    var n = Number(value)
    if (!isFinite(n) || n < min) return 0
    return Math.min(max, n)
  }

  function safeText(value, maxLength) {
    return String(value == null ? "" : value)
      .replace(/[\u0000-\u001f\u007f]/g, " ")
      .trim()
      .slice(0, maxLength)
  }

  function safeIp(value) {
    var s = String(value == null ? "" : value).trim()
    return /^[0-9A-Fa-f:.]{2,45}$/.test(s) ? s : ""
  }

  function safeFlag(value) {
    var s = safeText(value, 8)
    return s.length > 0 ? s : "🌐"
  }

  function parseModels(raw) {
    var out = []
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out
    for (var name in raw) {
      if (out.length >= 5) break
      if (typeof name !== "string" || name.length === 0 || name.length > 100) continue
      var item = raw[name]
      if (!item || typeof item !== "object") continue
      out.push({
        id: safeText(name, 80),
        tokens: safeNum(item.total_tokens, 0, 1e15),
        requests: clampInt(item.requests, 0, 1000000000)
      })
    }
    out.sort(function(a, b) { return b.tokens - a.tokens })
    return out.slice(0, 5)
  }

  function parseRecent(raw) {
    var out = []
    if (!Array.isArray(raw)) return out
    for (var i = 0; i < raw.length && out.length < 6; i++) {
      var entry = raw[i]
      if (!entry || typeof entry !== "object") continue
      var entryIp = safeIp(entry.ip)
      if (entryIp === "") continue
      out.push({
        ip: entryIp,
        flag: safeFlag(entry.flag),
        city: safeText(entry.city, 40),
        country: safeText(entry.country, 40),
        timestamp: safeText(entry.timestamp, 30)
      })
    }
    return out
  }

  function setOffline(reason) {
    reachable = false
    lastError = reason
  }

  function applyStats(raw) {
    if (!raw || raw.length > 262144) {
      setOffline("empty or oversized response")
      return
    }
    var data
    try {
      data = JSON.parse(raw)
    } catch (e) {
      setOffline("invalid JSON")
      return
    }
    if (!data || typeof data !== "object" || Array.isArray(data)) {
      setOffline("unexpected payload")
      return
    }

    var loc = (data.location && typeof data.location === "object") ? data.location : {}
    var code = String(loc.countryCode == null ? "" : loc.countryCode)

    reachable = true
    lastError = ""
    lastUpdated = Date.now()
    ip = safeIp(data.verified_ip)
    warpIp = safeIp(data.warp_reported_ip)
    flag = safeFlag(loc.flag)
    city = safeText(loc.city, 60)
    country = safeText(loc.country, 60)
    countryCode = /^[A-Za-z]{2}$/.test(code) ? code.toUpperCase() : ""
    rotations = clampInt(data.rotation_count, 0, 1000000000)
    quotaHits = clampInt(data.quota_hits, 0, 1000000000)
    tokens = safeNum(data.tokens_since_rotation, 0, 1e15)
    threshold = safeNum(data.auto_rotate_threshold_tokens, 0, 1e15)
    budget = safeNum(data.estimated_budget_tokens, 0, 1e15)
    totalRequests = clampInt(data.total_requests, 0, 1000000000)
    successfulRequests = clampInt(data.successful_requests, 0, 1000000000)
    rateLimitedRequests = clampInt(data.rate_limited_requests, 0, 1000000000)
    failedRequests = clampInt(data.failed_requests, 0, 1000000000)
    modelsCount = clampInt(data.active_models_count, 0, 1000000)
    uptimeSeconds = safeNum(data.uptime_seconds, 0, 1e12)
    rotatorStatus = safeText(data.rotator_status, 16)
    modelUsage = parseModels(data.model_usage)
    recentIps = parseRecent(data.recent_ips)
  }

  function refreshNow() {
    if (!statsProc.running) statsProc.running = true
  }

  // Right after an action (rotation, refresh) re-read the state shortly
  // after, instead of waiting for the next tick.
  function refreshSoon() {
    refreshTimer.restart()
  }

  function rotate() {
    if (rotating || rotateProc.running) return
    rotating = true
    rotateProc.running = true
  }

  function finishRotate(raw) {
    if (!rotating) return
    rotating = false
    var ok = false
    var newIp = ""
    if (raw && raw.length <= 65536) {
      try {
        var data = JSON.parse(raw)
        ok = data && data.status === "success"
        newIp = safeIp(data && data.verified_ip)
      } catch (e) {}
    }
    rotated(ok, newIp)
    refreshNow()
  }

  Process {
    id: statsProc
    command: ["curl", "-fsS", "-m", "4", poller.statsUrl]
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: poller.applyStats(text)
    }
    stderr: StdioCollector {
      waitForEnd: true
    }
  }

  Process {
    id: rotateProc
    command: {
      var args = ["curl", "-sS", "-m", "120", "-X", "POST"]
      if (poller.token !== "") args.push("-H", "X-Rotator-Token: " + poller.token)
      args.push(poller.rotateUrl)
      return args
    }
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: poller.finishRotate(text)
    }
    stderr: StdioCollector {
      waitForEnd: true
    }
    onExited: function(exitCode) {
      if (poller.rotating && exitCode !== 0) poller.finishRotate("")
    }
  }

  Timer { id: refreshTimer; interval: 400; onTriggered: poller.refreshNow() }

  Timer {
    interval: Math.max(5, poller.intervalSeconds) * 1000
    running: !poller.live
    repeat: true
    triggeredOnStart: true
    onTriggered: poller.refreshNow()
  }

  Timer {
    interval: 3000
    running: poller.live
    repeat: true
    triggeredOnStart: true
    onTriggered: poller.refreshNow()
  }
}
