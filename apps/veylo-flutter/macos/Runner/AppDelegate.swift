import Cocoa
import FlutterMacOS

@main
class AppDelegate: FlutterAppDelegate {
  /// A `stremio://` / `veylo://` link that arrived before Dart asked for it (cold start).
  private var pendingLink: String?
  private var linkChannel: FlutterMethodChannel?
  private var dartReady = false

  override func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
    return true
  }

  override func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool {
    return true
  }

  /// Called by MainFlutterWindow once the Flutter view exists.
  func attachLinks(_ controller: FlutterViewController) {
    let channel = FlutterMethodChannel(name: "veylo/app", binaryMessenger: controller.engine.binaryMessenger)
    channel.setMethodCallHandler { [weak self] call, result in
      if call.method == "initialLink" {
        // Dart asks once after start-up; from then on links are pushed to it.
        self?.dartReady = true
        let link = self?.pendingLink
        self?.pendingLink = nil
        result(link)
      } else {
        result(FlutterMethodNotImplemented)
      }
    }
    linkChannel = channel
  }

  override func application(_ application: NSApplication, open urls: [URL]) {
    for url in urls where ["stremio", "veylo"].contains(url.scheme?.lowercased() ?? "") {
      if dartReady, let channel = linkChannel {
        channel.invokeMethod("link", arguments: url.absoluteString)
      } else {
        pendingLink = url.absoluteString
      }
    }
  }
}
