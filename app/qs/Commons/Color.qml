pragma Singleton
import QtQuick

// Standalone shim for qs.Commons.Color: fixed palette for the preview,
// same API used by PanelContent.
QtObject {
  readonly property color foreground: "#c9cdd6"
  readonly property color background: "#11151b"
  readonly property color accent: "#8f96ee"
  readonly property color urgent: "#e06065"
  readonly property color warning: "#d9a441"
  readonly property color muted: "#707880"
  readonly property QtObject popups: QtObject {
    readonly property color background: "#11151b"
    readonly property color text: "#c9cdd6"
    readonly property color border: "#8f96ee"
  }
}