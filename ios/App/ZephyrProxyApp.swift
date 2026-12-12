import SwiftUI
import NetworkExtension

@main
struct ZephyrProxyApp: App {
    var body: some Scene {
        WindowGroup {
            ContentView()
        }
    }
}

/// Minimal control screen: start/stop the packet tunnel and show its status.
/// (Mirror of the Android MainActivity; on iOS the tunnel captures all
/// device traffic — there is no per-app filtering.)
struct ContentView: View {
    @State private var statusText = "Status: unknown"
    @State private var manager: NETunnelProviderManager?

    var body: some View {
        VStack(spacing: 16) {
            Text("ZephyrProxy (iOS)")
                .font(.title)
            Text("Intercepts this device's traffic through a packet tunnel (UDP/TCP relay).")
                .font(.footnote)
                .multilineTextAlignment(.center)
            Text(statusText)
            HStack(spacing: 16) {
                Button("Start VPN") { startTunnel() }
                Button("Stop") { manager?.connection.stopVPNTunnel() }
            }
            .buttonStyle(.borderedProminent)
            Spacer()
        }
        .padding()
        .onAppear(perform: loadManager)
    }

    private func loadManager() {
        NETunnelProviderManager.loadAllFromPreferences { managers, _ in
            let mgr = managers?.first ?? NETunnelProviderManager()
            self.manager = mgr
            NotificationCenter.default.addObserver(
                forName: .NEVPNStatusDidChange, object: mgr.connection, queue: .main
            ) { _ in
                self.refreshStatus()
            }
            self.refreshStatus()
        }
    }

    private func refreshStatus() {
        switch manager?.connection.status {
        case .connected: statusText = "Status: running"
        case .connecting, .reasserting: statusText = "Status: connecting"
        default: statusText = "Status: stopped"
        }
    }

    private func startTunnel() {
        guard let manager else { return }
        let proto = NETunnelProviderProtocol()
        proto.providerBundleIdentifier = "com.zephyrproxy.app.tunnel"
        proto.serverAddress = "ZephyrProxy"
        manager.protocolConfiguration = proto
        manager.localizedDescription = "ZephyrProxy"
        manager.isEnabled = true
        manager.saveToPreferences { _ in
            manager.loadFromPreferences { _ in
                do {
                    try manager.connection.startVPNTunnel()
                    self.refreshStatus()
                } catch {
                    self.statusText = "Status: start failed (\(error.localizedDescription))"
                }
            }
        }
    }
}
