import QtQuick
import Quickshell
import Quickshell.Io

// Standalone shim for Commons.Translations: loads the JSON catalogs from
// the given `directory` and answers t()/tn() with fallback to the base
// language and then to English. The language comes from IP_ROTATOR_LANG
// (default "en"), the same variable the preview shell reads.
QtObject {
  id: root

  property var directory: ""

  readonly property string directoryPath: String(directory).replace(/^file:\/\//, "").replace(/\/+$/, "")
  readonly property string lang: Quickshell.env("IP_ROTATOR_LANG") || "en"
  readonly property string baseLanguage: lang.split("-")[0]

  function catalogPath(code) {
    return root.directoryPath !== "" ? root.directoryPath + "/" + code + ".json" : ""
  }

  readonly property var englishStrings: parseCatalog(englishFile.text())
  readonly property var baseStrings: parseCatalog(baseFile.text())
  readonly property var languageStrings: parseCatalog(languageFile.text())

  readonly property var strings: {
    var merged = ({})
    var layers = [root.englishStrings, root.baseStrings, root.languageStrings]
    for (var i = 0; i < layers.length; i++)
      for (var key in layers[i])
        if (typeof layers[i][key] === "string" || (layers[i][key] && typeof layers[i][key] === "object")) merged[key] = layers[i][key]
    return merged
  }

  function t(key, fallback) {
    var value = root.strings[key]
    if (value && typeof value === "object") value = value.other
    if (typeof value === "string" && value.length > 0) return value
    return fallback !== undefined ? fallback : key
  }

  function tn(key, count, fallback) {
    var layers = [[root.languageStrings, root.lang], [root.baseStrings, root.baseLanguage], [root.englishStrings, "en"]]
    for (var i = 0; i < layers.length; i++) {
      var value = pickForm(layers[i][0][key], layers[i][1], count)
      if (typeof value === "string" && value.length > 0) return value
    }
    return fallback !== undefined ? fallback : key
  }

  function pickForm(entry, language, count) {
    if (!entry) return undefined
    if (typeof entry === "string") return entry
    if (typeof entry !== "object") return undefined
    if (count === 1 && typeof entry.one === "string") return entry.one
    if (typeof entry.other === "string") return entry.other
    return undefined
  }

  function parseCatalog(raw) {
    try {
      var parsed = JSON.parse(raw || "{}")
      return (parsed && typeof parsed === "object" && !Array.isArray(parsed)) ? parsed : ({})
    } catch (e) {
      return ({})
    }
  }

  property FileView englishFile: FileView {
    path: root.catalogPath("en")
    blockLoading: true
    printErrors: false
  }

  property FileView baseFile: FileView {
    path: root.baseLanguage !== root.lang && root.baseLanguage !== "en" ? root.catalogPath(root.baseLanguage) : ""
    blockLoading: true
    printErrors: false
  }

  property FileView languageFile: FileView {
    path: root.lang !== "en" ? root.catalogPath(root.lang) : ""
    blockLoading: true
    printErrors: false
  }
}