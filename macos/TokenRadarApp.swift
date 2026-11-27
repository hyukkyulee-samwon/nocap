import AppKit
import SwiftUI
import WebKit

// MARK: - API Models

struct TRDashboard: Decodable {
    let summary: TRSummary
    let recommendations: [TRRec]
    let accounts: [TRAccount]
}

struct TRSummary: Decodable {
    let total_accounts: Int
    let total_banked_resets: Int
    let expiring_banked_resets_7d: Int
    let total_available_tokens: UInt64
    let total_available_value_usd: Double
}

struct TRRec: Decodable, Identifiable {
    var id: String { account_id }
    let rank: Int
    let account_id: String
    let provider: String
    let provider_name: String
    let label: String
    let tier_label: String
    let score: Double
    let headline: String
    let weekly_remaining: Double?
    let total_available_tokens: UInt64?
    let banked_count: Int
}

struct TRAccount: Decodable, Identifiable {
    let id: String
    let provider: String
    let label: String
    let token_estimate: TRTokenEstimate
    let windows: [TRWindow]
    let banked_resets: [TRBanked]
}

struct TRTokenEstimate: Decodable {
    let tier_label: String
    let total_available_tokens: UInt64?
}

struct TRWindow: Decodable {
    let label: String
    let remaining_percent: Double?
}

struct TRBanked: Decodable {
    let id: String
}

func formatTokensShort(_ n: UInt64?) -> String {
    guard let n = n else { return "—" }
    if n >= 1_000_000_000 { return String(format: "%.1fB", Double(n) / 1_000_000_000.0) }
    if n >= 1_000_000 { return String(format: "%.0fM", Double(n) / 1_000_000.0) }
    if n >= 1_000 { return String(format: "%.0fK", Double(n) / 1_000.0) }
    return "\(n)"
}

func providerColor(_ provider: String) -> Color {
    switch provider {
    case "antigravity": return Color(red: 0.15, green: 0.39, blue: 0.92)
    case "codex": return Color(red: 0.06, green: 0.73, blue: 0.51)
    case "claude": return Color(red: 0.85, green: 0.47, blue: 0.02)
    default: return .gray
    }
}

// MARK: - Store

final class RadarStore: ObservableObject {
    @Published var dashboard: TRDashboard?
    @Published var loading = false
    @Published var errorText: String?
    var onStatusChange: ((String) -> Void)?

    private var timer: Timer?

    func startPolling() {
        refresh(forceBackend: false)
        timer = Timer.scheduledTimer(withTimeInterval: 30, repeats: true) { [weak self] _ in
            self?.refresh(forceBackend: false)
        }
    }

    func refresh(forceBackend: Bool) {
        loading = true
        let endpoint = forceBackend ? "http://127.0.0.1:4747/api/refresh" : "http://127.0.0.1:4747/api/dashboard"
        guard let url = URL(string: endpoint) else { return }
        var req = URLRequest(url: url)
        req.httpMethod = forceBackend ? "POST" : "GET"
        req.timeoutInterval = 12

        URLSession.shared.dataTask(with: req) { [weak self] data, _, err in
            DispatchQueue.main.async {
                guard let self = self else { return }
                self.loading = false
                if let err = err {
                    self.errorText = err.localizedDescription
                    self.onStatusChange?("nocap · offline")
                    return
                }
                guard let data = data else { return }
                do {
                    let decoded = try JSONDecoder().decode(TRDashboard.self, from: data)
                    self.dashboard = decoded
                    self.errorText = nil
                    let totalStr = formatTokensShort(decoded.summary.total_available_tokens)
                    let alertDot = decoded.summary.expiring_banked_resets_7d > 0 ? "● " : ""
                    self.onStatusChange?("\(alertDot)nocap \(totalStr)")
                } catch {
                    self.errorText = "Parse error"
                }
            }
        }.resume()
    }
}

// MARK: - Popover SwiftUI View

struct MenuBarPopoverView: View {
    @ObservedObject var store: RadarStore
    let onOpenWindow: () -> Void
    let onOpenBrowser: () -> Void
    let onQuit: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            // Header
            HStack {
                Text("nocap")
                    .font(.system(size: 13, weight: .semibold))
                Spacer()
                if let s = store.dashboard?.summary {
                    Text("~\(formatTokensShort(s.total_available_tokens)) tok")
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundColor(.secondary)
                }
                Button(action: { store.refresh(forceBackend: true) }) {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11, weight: .medium))
                }
                .buttonStyle(.plain)
                .disabled(store.loading)
                .help("전체 새로고침")
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)

            Divider()

            if let dash = store.dashboard {
                // #1 Recommendation
                if let top = dash.recommendations.first {
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 6) {
                            Text("01")
                                .font(.system(size: 10, weight: .semibold, design: .monospaced))
                                .foregroundColor(.secondary)
                            Circle()
                                .fill(providerColor(top.provider))
                                .frame(width: 6, height: 6)
                            Text(top.label)
                                .font(.system(size: 12, weight: .semibold))
                                .lineLimit(1)
                            Spacer()
                            Text(top.tier_label)
                                .font(.system(size: 10, weight: .medium, design: .monospaced))
                                .foregroundColor(.secondary)
                        }
                        Text(top.headline)
                            .font(.system(size: 11))
                            .foregroundColor(.secondary)
                            .lineLimit(2)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .background(Color.primary.opacity(0.03))

                    Divider()
                }

                // Accounts list
                ScrollView {
                    VStack(spacing: 0) {
                        ForEach(dash.accounts) { acc in
                            HStack(spacing: 8) {
                                Circle()
                                    .fill(providerColor(acc.provider))
                                    .frame(width: 6, height: 6)
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(acc.label)
                                        .font(.system(size: 12, weight: .medium))
                                        .lineLimit(1)
                                    Text(acc.token_estimate.tier_label)
                                        .font(.system(size: 10, design: .monospaced))
                                        .foregroundColor(.secondary)
                                }
                                Spacer()
                                VStack(alignment: .trailing, spacing: 1) {
                                    Text("~\(formatTokensShort(acc.token_estimate.total_available_tokens))")
                                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                                    HStack(spacing: 4) {
                                        if let pct = acc.windows.first?.remaining_percent {
                                            Text("\(Int(pct.rounded()))%")
                                        }
                                        if !acc.banked_resets.isEmpty {
                                            Text("BR \(acc.banked_resets.count)")
                                        }
                                    }
                                    .font(.system(size: 10, design: .monospaced))
                                    .foregroundColor(.secondary)
                                }
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .contentShape(Rectangle())
                            .onTapGesture { onOpenWindow() }

                            Divider().padding(.leading, 14)
                        }
                    }
                }
                .frame(maxHeight: 230)
            } else {
                VStack(spacing: 6) {
                    ProgressView().scaleEffect(0.7)
                    Text(store.errorText ?? "서버 연결 중...")
                        .font(.system(size: 11))
                        .foregroundColor(.secondary)
                }
                .frame(maxWidth: .infinity)
                .padding(24)
            }

            Divider()

            // Footer Actions
            HStack(spacing: 8) {
                Button("대시보드 앱 열기", action: onOpenWindow)
                    .font(.system(size: 11, weight: .semibold))
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)

                Button("브라우저", action: onOpenBrowser)
                    .font(.system(size: 11))
                    .buttonStyle(.bordered)
                    .controlSize(.small)

                Spacer()

                Button("종료", action: onQuit)
                    .font(.system(size: 11))
                    .buttonStyle(.plain)
                    .foregroundColor(.secondary)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
        }
        .frame(width: 340)
    }
}

// MARK: - WKWebView Window Delegate

final class WebNavigationDelegate: NSObject, WKNavigationDelegate, WKUIDelegate {
    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if let url = navigationAction.request.url {
            NSWorkspace.shared.open(url)
        }
        return nil
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        if let url = navigationAction.request.url,
           let host = url.host,
           host != "127.0.0.1" && host != "localhost" {
            NSWorkspace.shared.open(url)
            decisionHandler(.cancel)
            return
        }
        decisionHandler(.allow)
    }
}

// MARK: - AppDelegate

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private var statusItem: NSStatusItem!
    private var popover: NSPopover!
    private var mainWindow: NSWindow?
    private var webView: WKWebView?
    private let webDelegate = WebNavigationDelegate()
    private let store = RadarStore()
    private var backendProcess: Process?

    func applicationDidFinishLaunching(_ notification: Notification) {
        ensureBackendRunning()
        setupStatusBar()
        store.onStatusChange = { [weak self] title in
            self?.statusItem.button?.title = title
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.6) { [weak self] in
            self?.store.startPolling()
        }
        openDashboardWindow()
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        openDashboardWindow()
        return true
    }

    func applicationWillTerminate(_ notification: Notification) {
        if let proc = backendProcess, proc.isRunning {
            proc.terminate()
        }
    }

    private func setupStatusBar() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        statusItem.button?.title = "nocap"
        statusItem.button?.font = NSFont.monospacedSystemFont(ofSize: 12, weight: .medium)
        statusItem.button?.action = #selector(togglePopover)
        statusItem.button?.target = self

        let pop = NSPopover()
        pop.behavior = .transient
        pop.contentSize = NSSize(width: 340, height: 360)
        pop.contentViewController = NSHostingController(
            rootView: MenuBarPopoverView(
                store: store,
                onOpenWindow: { [weak self] in
                    self?.popover.performClose(nil)
                    self?.openDashboardWindow()
                },
                onOpenBrowser: { [weak self] in
                    self?.popover.performClose(nil)
                    if let url = URL(string: "http://127.0.0.1:4747") {
                        NSWorkspace.shared.open(url)
                    }
                },
                onQuit: {
                    NSApp.terminate(nil)
                }
            )
        )
        popover = pop
    }

    @objc private func togglePopover() {
        guard let button = statusItem.button else { return }
        if popover.isShown {
            popover.performClose(nil)
        } else {
            store.refresh(forceBackend: false)
            popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    private func openDashboardWindow() {
        if let win = mainWindow {
            win.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            webView?.reload()
            return
        }

        let config = WKWebViewConfiguration()
        let wv = WKWebView(frame: .zero, configuration: config)
        wv.navigationDelegate = webDelegate
        wv.uiDelegate = webDelegate
        if let url = URL(string: "http://127.0.0.1:4747") {
            wv.load(URLRequest(url: url))
        }
        webView = wv

        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1240, height: 820),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = "nocap"
        win.center()
        win.isReleasedWhenClosed = false
        win.delegate = self
        win.contentView = wv
        win.makeKeyAndOrderFront(nil)
        mainWindow = win
        NSApp.activate(ignoringOtherApps: true)
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        // Keep running in menu bar when window is closed
        sender.orderOut(nil)
        return false
    }

    private func ensureBackendRunning() {
        guard let url = URL(string: "http://127.0.0.1:4747/api/health") else { return }
        let sem = DispatchSemaphore(value: 0)
        var alive = false
        var req = URLRequest(url: url)
        req.timeoutInterval = 1.0
        URLSession.shared.dataTask(with: req) { _, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode == 200 {
                alive = true
            }
            sem.signal()
        }.resume()
        _ = sem.wait(timeout: .now() + 1.2)
        if alive { return }

        guard let resDir = Bundle.main.resourceURL else { return }
        let bin = resDir.appendingPathComponent("token-radar")
        guard FileManager.default.isExecutableFile(atPath: bin.path) else { return }

        let proc = Process()
        proc.executableURL = bin
        proc.currentDirectoryURL = resDir
        try? proc.run()
        backendProcess = proc
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = AppDelegate()
app.delegate = delegate
app.run()
