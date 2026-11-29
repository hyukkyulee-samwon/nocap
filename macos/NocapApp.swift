import AppKit
import ApplicationServices
import SwiftUI
import WebKit

// MARK: - API Models

struct TRServiceStatus: Decodable, Identifiable {
    var id: String { name }
    let provider: String
    let name: String
    let indicator: String
    let description: String
    let url: String
}

struct TRDashboard: Decodable {
    let summary: TRSummary
    let recommendations: [TRRec]
    let accounts: [TRAccount]
    let menu_bar_mode: String?
    let service_status: [TRServiceStatus]?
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
    let enabled: Bool
    let is_active_local: Bool?
    let has_credentials: Bool?
    let earliest_banked_expiry_hours: Double?
    let token_estimate: TRTokenEstimate
    let windows: [TRWindow]
    let banked_resets: [TRBanked]
}

struct TRTokenEstimate: Decodable {
    let tier_label: String
    let weekly_capacity_tokens: UInt64
    let remaining_weekly_tokens: UInt64?
    let total_available_tokens: UInt64?
}

struct TRWindow: Decodable {
    let label: String
    let remaining_percent: Double?
}

struct TRBanked: Decodable {
    let id: String
}

func primaryWindowPercent(_ acc: TRAccount) -> Double? {
    if let wk = acc.windows.first(where: {
        let l = $0.label.lowercased()
        return l.contains("weekly") || l.contains("7d")
    })?.remaining_percent {
        return wk
    }
    return acc.windows.first?.remaining_percent
}

/// Capacity-weighted overall remaining percentage across all enabled accounts.
func computeOverallRemainingPercent(_ dash: TRDashboard) -> Int? {
    var totalRem: Double = 0
    var totalCap: Double = 0
    for acc in dash.accounts where acc.enabled {
        if let rem = acc.token_estimate.remaining_weekly_tokens, acc.token_estimate.weekly_capacity_tokens > 0 {
            totalRem += Double(rem)
            totalCap += Double(acc.token_estimate.weekly_capacity_tokens)
        }
    }
    if totalCap > 0 {
        return Int(((totalRem / totalCap) * 100.0).rounded().clamped(to: 0...100))
    }
    let pcts = dash.accounts.filter { $0.enabled }.compactMap { primaryWindowPercent($0) }
    guard !pcts.isEmpty else { return nil }
    let avg = pcts.reduce(0, +) / Double(pcts.count)
    return Int(avg.rounded().clamped(to: 0...100))
}

/// Formats the macOS menu bar string according to the user's chosen `menu_bar_mode`
/// ("overall" | "providers" | "cook_first" | "urgent_reset") and prepends ⚠ if an AI incident is active.
func formatMenuBarTitle(_ dash: TRDashboard) -> String {
    let mode = dash.menu_bar_mode ?? "overall"
    let hasIncident = (dash.service_status ?? []).contains {
        $0.indicator != "none" && $0.indicator != "unknown"
    }
    let prefix = hasIncident ? "⚠ " : ""

    switch mode {
    case "providers":
        var parts: [String] = []
        let order: [(String, String)] = [("codex", "C"), ("claude", "L"), ("antigravity", "A")]
        for (prov, short) in order {
            let pcts = dash.accounts
                .filter { $0.enabled && $0.provider == prov }
                .compactMap { primaryWindowPercent($0) }
            if !pcts.isEmpty {
                let avg = Int((pcts.reduce(0, +) / Double(pcts.count)).rounded().clamped(to: 0...100))
                parts.append("\(short)\(avg)")
            }
        }
        if !parts.isEmpty {
            return prefix + parts.joined(separator: " ")
        }
    case "cook_first":
        if let top = dash.recommendations.first {
            if let wk = top.weekly_remaining {
                return "\(prefix)#1 \(Int(wk.rounded()))%"
            }
            if let acc = dash.accounts.first(where: { $0.id == top.account_id }),
               let pct = primaryWindowPercent(acc) {
                return "\(prefix)#1 \(Int(pct.rounded()))%"
            }
        }
    case "urgent_reset":
        let earliestHours = dash.accounts
            .filter { $0.enabled }
            .compactMap { $0.earliest_banked_expiry_hours }
            .filter { $0 > 0 }
            .min()
        if let h = earliestHours {
            if h >= 24 {
                let d = Int(h / 24)
                let remH = Int(h.truncatingRemainder(dividingBy: 24))
                return "\(prefix)\(d)d\(remH)h"
            } else {
                let hrs = Int(h)
                let mins = Int((h - Double(hrs)) * 60)
                return "\(prefix)\(hrs)h\(mins)m"
            }
        }
    default:
        break
    }

    if let pct = computeOverallRemainingPercent(dash) {
        return "\(prefix)\(pct)%"
    }
    return "\(prefix)--%"
}

extension Double {
    func clamped(to range: ClosedRange<Double>) -> Double {
        min(max(self, range.lowerBound), range.upperBound)
    }
}

func quotaBarColor(_ pct: Double?) -> Color {
    guard let p = pct else { return .secondary }
    if p <= 15 { return Color(red: 0.86, green: 0.15, blue: 0.15) }
    if p <= 35 { return Color(red: 0.85, green: 0.47, blue: 0.02) }
    return Color(red: 0.09, green: 0.64, blue: 0.29)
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

struct TRSetupStatus: Decodable {
    let launch_at_login: Bool
}

struct TRUpdateStatus: Decodable {
    let current_version: String
    let latest_version: String?
    let update_available: Bool
    let updating: Bool
}

// MARK: - Store

final class RadarStore: ObservableObject {
    @Published var dashboard: TRDashboard?
    @Published var loading = false
    @Published var errorText: String?
    @Published var launchAtLogin = false
    @Published var updateAvailable = false
    @Published var latestVersion: String?
    @Published var isUpdating = false
    var onStatusChange: ((String) -> Void)?
    var onConnectionLost: (() -> Void)?

    private var timer: Timer?

    func startPolling() {
        refresh(forceBackend: false)
        fetchSetupStatus()
        fetchUpdateStatus()
        timer = Timer.scheduledTimer(withTimeInterval: 30, repeats: true) { [weak self] _ in
            self?.refresh(forceBackend: false)
        }
    }

    func fetchUpdateStatus() {
        guard let url = URL(string: "http://127.0.0.1:4747/api/update/status") else { return }
        URLSession.shared.dataTask(with: url) { [weak self] data, _, _ in
            guard let data = data,
                  let decoded = try? JSONDecoder().decode(TRUpdateStatus.self, from: data) else { return }
            DispatchQueue.main.async {
                self?.updateAvailable = decoded.update_available
                self?.latestVersion = decoded.latest_version
                self?.isUpdating = decoded.updating
            }
        }.resume()
    }

    func applyUpdate() {
        guard let url = URL(string: "http://127.0.0.1:4747/api/update/apply") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        DispatchQueue.main.async { self.isUpdating = true }
        URLSession.shared.dataTask(with: req) { [weak self] _, _, _ in
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.0) {
                self?.fetchUpdateStatus()
            }
        }.resume()
    }

    func fetchSetupStatus() {
        guard let url = URL(string: "http://127.0.0.1:4747/api/setup/status") else { return }
        URLSession.shared.dataTask(with: url) { [weak self] data, _, _ in
            guard let data = data,
                  let decoded = try? JSONDecoder().decode(TRSetupStatus.self, from: data) else { return }
            DispatchQueue.main.async {
                self?.launchAtLogin = decoded.launch_at_login
            }
        }.resume()
    }

    func toggleLaunchAtLogin() {
        let next = !launchAtLogin
        guard let url = URL(string: "http://127.0.0.1:4747/api/setup/autostart") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["enabled": next])
        URLSession.shared.dataTask(with: req) { [weak self] _, resp, _ in
            if let http = resp as? HTTPURLResponse, (200...299).contains(http.statusCode) {
                DispatchQueue.main.async {
                    self?.launchAtLogin = next
                }
            }
        }.resume()
    }

    func activateCodexAccount(id: String) {
        guard let encoded = id.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed),
              let url = URL(string: "http://127.0.0.1:4747/api/accounts/\(encoded)/activate-codex") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        URLSession.shared.dataTask(with: req) { [weak self] _, _, _ in
            DispatchQueue.main.async {
                self?.refresh(forceBackend: false)
            }
        }.resume()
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
                    self.onStatusChange?("--%")
                    self.onConnectionLost?()
                    return
                }
                guard let data = data else { return }
                do {
                    let decoded = try JSONDecoder().decode(TRDashboard.self, from: data)
                    self.dashboard = decoded
                    self.errorText = nil
                    self.onStatusChange?(formatMenuBarTitle(decoded))
                } catch {
                    self.errorText = "Parse error"
                }
            }
        }.resume()
    }
}

// MARK: - Brand Icon Drawing

func makeMenuBarIcon() -> NSImage {
    let size = NSSize(width: 16, height: 16)
    let img = NSImage(size: size, flipped: true) { _ in
        let color = NSColor.black

        // Split ceiling ("cap" broken open)
        color.withAlphaComponent(0.55).setFill()
        NSBezierPath(roundedRect: NSRect(x: 1.0, y: 4.5, width: 3.6, height: 1.25), xRadius: 0.6, yRadius: 0.6).fill()
        NSBezierPath(roundedRect: NSRect(x: 11.4, y: 4.5, width: 3.6, height: 1.25), xRadius: 0.6, yRadius: 0.6).fill()

        // Left quota bar
        color.withAlphaComponent(0.78).setFill()
        NSBezierPath(roundedRect: NSRect(x: 1.6, y: 7.4, width: 2.8, height: 6.6), xRadius: 0.8, yRadius: 0.8).fill()

        // Center uncapped pillar breaking through the ceiling
        color.setFill()
        let center = NSBezierPath()
        center.move(to: NSPoint(x: 6.6, y: 14.0))
        center.line(to: NSPoint(x: 6.6, y: 3.2))
        center.line(to: NSPoint(x: 9.4, y: 1.7))
        center.line(to: NSPoint(x: 9.4, y: 14.0))
        center.close()
        center.fill()

        // Right quota bar
        color.withAlphaComponent(0.52).setFill()
        NSBezierPath(roundedRect: NSRect(x: 11.6, y: 9.2, width: 2.8, height: 4.8), xRadius: 0.8, yRadius: 0.8).fill()
        return true
    }
    img.isTemplate = true
    return img
}

struct NocapLogoBadge: View {
    var size: CGFloat = 18

    var body: some View {
        Canvas { context, canvasSize in
            let s = min(canvasSize.width, canvasSize.height) / 64.0

            // Obsidian glass squircle tile
            let bgRect = CGRect(x: 2 * s, y: 2 * s, width: 60 * s, height: 60 * s)
            let bgPath = RoundedRectangle(cornerRadius: 15 * s).path(in: bgRect)
            context.fill(
                bgPath,
                with: .linearGradient(
                    Gradient(colors: [
                        Color(red: 0.14, green: 0.145, blue: 0.17),
                        Color(red: 0.035, green: 0.035, blue: 0.043),
                    ]),
                    startPoint: CGPoint(x: 8 * s, y: 2 * s),
                    endPoint: CGPoint(x: 56 * s, y: 62 * s)
                )
            )

            // Minimalist athletic baseball cap silhouette
            var cap = Path()
            cap.move(to: CGPoint(x: 11.5 * s, y: 39.2 * s))
            cap.addCurve(
                to: CGPoint(x: 29.5 * s, y: 20.5 * s),
                control1: CGPoint(x: 11.5 * s, y: 27.6 * s),
                control2: CGPoint(x: 18.8 * s, y: 20.5 * s)
            )
            cap.addCurve(
                to: CGPoint(x: 43.2 * s, y: 33.4 * s),
                control1: CGPoint(x: 38.6 * s, y: 20.5 * s),
                control2: CGPoint(x: 42.6 * s, y: 26.2 * s)
            )
            cap.addLine(to: CGPoint(x: 52.8 * s, y: 35.4 * s))
            cap.addCurve(
                to: CGPoint(x: 53.6 * s, y: 39.2 * s),
                control1: CGPoint(x: 54.6 * s, y: 35.8 * s),
                control2: CGPoint(x: 55.1 * s, y: 38.0 * s)
            )
            cap.addCurve(
                to: CGPoint(x: 38.8 * s, y: 41.8 * s),
                control1: CGPoint(x: 50.7 * s, y: 41.4 * s),
                control2: CGPoint(x: 45.2 * s, y: 42.2 * s)
            )
            cap.addLine(to: CGPoint(x: 16.2 * s, y: 41.8 * s))
            cap.addCurve(
                to: CGPoint(x: 11.5 * s, y: 39.2 * s),
                control1: CGPoint(x: 13.6 * s, y: 41.8 * s),
                control2: CGPoint(x: 11.5 * s, y: 40.9 * s)
            )
            cap.closeSubpath()
            context.fill(cap, with: .color(.white))

            // Dark negative-space channel along the slash
            var cut = Path()
            cut.move(to: CGPoint(x: 14.5 * s, y: 49.5 * s))
            cut.addLine(to: CGPoint(x: 49.5 * s, y: 14.5 * s))
            context.stroke(
                cut,
                with: .color(Color(red: 0.055, green: 0.06, blue: 0.075)),
                style: StrokeStyle(lineWidth: 9.8 * s, lineCap: .round)
            )

            // Luminous mint-emerald "no cap" diagonal slash
            var slash = Path()
            slash.move(to: CGPoint(x: 15.5 * s, y: 48.5 * s))
            slash.addLine(to: CGPoint(x: 48.5 * s, y: 15.5 * s))
            context.stroke(
                slash,
                with: .linearGradient(
                    Gradient(colors: [
                        Color(red: 0.06, green: 0.725, blue: 0.505),
                        Color(red: 0.20, green: 0.83, blue: 0.60),
                        Color(red: 0.655, green: 0.95, blue: 0.815),
                    ]),
                    startPoint: CGPoint(x: 15 * s, y: 49 * s),
                    endPoint: CGPoint(x: 49 * s, y: 15 * s)
                ),
                style: StrokeStyle(lineWidth: 5.2 * s, lineCap: .round)
            )
        }
        .frame(width: size, height: size)
    }
}

// MARK: - Popover SwiftUI View

struct MenuBarPopoverView: View {
    @ObservedObject var store: RadarStore
    let onOpenWindow: () -> Void
    let onOpenSettings: () -> Void
    let onOpenBrowser: () -> Void
    let onQuit: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            // Header
            HStack(spacing: 6) {
                NocapLogoBadge(size: 18)
                Text("nocap")
                    .font(.system(size: 13, weight: .semibold))
                Spacer()
                if let dash = store.dashboard, let pct = computeOverallRemainingPercent(dash) {
                    Text("\(pct)% left")
                        .font(.system(size: 11, weight: .semibold, design: .monospaced))
                        .foregroundColor(.secondary)
                }
                Button(action: onOpenSettings) {
                    Image(systemName: "gearshape")
                        .font(.system(size: 11, weight: .medium))
                }
                .buttonStyle(.plain)
                .help("Settings & Updates (⌘,)")
                Button(action: { store.refresh(forceBackend: true) }) {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11, weight: .medium))
                }
                .buttonStyle(.plain)
                .disabled(store.loading)
                .help("Refresh all")
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)

            Divider()

            if store.updateAvailable {
                HStack(spacing: 8) {
                    Image(systemName: "arrow.up.circle.fill")
                        .font(.system(size: 12))
                        .foregroundColor(Color(red: 0.09, green: 0.64, blue: 0.29))
                    Text(store.isUpdating
                         ? "Updating nocap..."
                         : "Update available\(store.latestVersion.map { " (v\($0))" } ?? "")")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundColor(.primary)
                    Spacer()
                    if !store.isUpdating {
                        Button("Update") {
                            store.applyUpdate()
                        }
                        .font(.system(size: 10, weight: .semibold))
                        .buttonStyle(.borderedProminent)
                        .controlSize(.mini)
                    }
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
                .background(Color(red: 0.09, green: 0.64, blue: 0.29).opacity(0.10))

                Divider()
            }

            if let dash = store.dashboard {
                // Live Service Incident Banner (only visible when OpenAI/Anthropic reports an incident)
                let incidents = (dash.service_status ?? []).filter {
                    $0.indicator != "none" && $0.indicator != "unknown"
                }
                if !incidents.isEmpty {
                    HStack(spacing: 6) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.system(size: 11))
                            .foregroundColor(.orange)
                        Text(incidents.map { "\($0.name): \($0.description)" }.joined(separator: " · "))
                            .font(.system(size: 10.5, weight: .medium))
                            .lineLimit(2)
                        Spacer()
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 7)
                    .background(Color.orange.opacity(0.12))
                    .contentShape(Rectangle())
                    .onTapGesture {
                        if let first = incidents.first, let u = URL(string: first.url) {
                            NSWorkspace.shared.open(u)
                        }
                    }

                    Divider()
                }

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
                            let pct = primaryWindowPercent(acc)
                            VStack(alignment: .leading, spacing: 5) {
                                HStack(spacing: 8) {
                                    Circle()
                                        .fill(providerColor(acc.provider))
                                        .frame(width: 6, height: 6)
                                    VStack(alignment: .leading, spacing: 1) {
                                        HStack(spacing: 5) {
                                            Text(acc.label)
                                                .font(.system(size: 12, weight: .medium))
                                                .lineLimit(1)
                                            if acc.provider == "codex" && acc.is_active_local == true {
                                                Text("ACTIVE")
                                                    .font(.system(size: 8.5, weight: .bold, design: .monospaced))
                                                    .padding(.horizontal, 4)
                                                    .padding(.vertical, 1)
                                                    .background(Color(red: 0.09, green: 0.64, blue: 0.29).opacity(0.16))
                                                    .foregroundColor(Color(red: 0.09, green: 0.64, blue: 0.29))
                                                    .cornerRadius(3)
                                            }
                                        }
                                        Text(acc.token_estimate.tier_label)
                                            .font(.system(size: 10, design: .monospaced))
                                            .foregroundColor(.secondary)
                                    }
                                    Spacer()
                                    if acc.provider == "codex" && acc.is_active_local != true && acc.has_credentials == true {
                                        Button("Switch") {
                                            store.activateCodexAccount(id: acc.id)
                                        }
                                        .font(.system(size: 9.5, weight: .semibold))
                                        .buttonStyle(.bordered)
                                        .controlSize(.mini)
                                        .help("Switch active ~/.codex/auth.json to this account")
                                    }
                                    VStack(alignment: .trailing, spacing: 1) {
                                        Text(pct != nil ? "\(Int(pct!.rounded()))%" : "—")
                                            .font(.system(size: 12, weight: .bold, design: .monospaced))
                                        if !acc.banked_resets.isEmpty {
                                            Text("+\(acc.banked_resets.count) BR")
                                                .font(.system(size: 10, design: .monospaced))
                                                .foregroundColor(.secondary)
                                        }
                                    }
                                }
                                GeometryReader { geo in
                                    ZStack(alignment: .leading) {
                                        RoundedRectangle(cornerRadius: 2)
                                            .fill(Color.primary.opacity(0.08))
                                        RoundedRectangle(cornerRadius: 2)
                                            .fill(quotaBarColor(pct))
                                            .frame(width: geo.size.width * CGFloat((pct ?? 0).clamped(to: 0...100) / 100.0))
                                    }
                                }
                                .frame(height: 4)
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
                    Text(store.errorText ?? "Connecting...")
                        .font(.system(size: 11))
                        .foregroundColor(.secondary)
                }
                .frame(maxWidth: .infinity)
                .padding(24)
            }

            Divider()

            // Launch at Login toggle row
            HStack {
                Image(systemName: "power")
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
                Text("Launch at Login")
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
                Spacer()
                Toggle("", isOn: Binding(
                    get: { store.launchAtLogin },
                    set: { _ in store.toggleLaunchAtLogin() }
                ))
                .labelsHidden()
                .toggleStyle(.switch)
                .controlSize(.mini)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 6)

            Divider()

            // Footer Actions
            HStack(spacing: 8) {
                Button("Open Dashboard", action: onOpenWindow)
                    .font(.system(size: 11, weight: .semibold))
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)

                Button("Browser", action: onOpenBrowser)
                    .font(.system(size: 11))
                    .buttonStyle(.bordered)
                    .controlSize(.small)

                Spacer()

                Button("Quit", action: onQuit)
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

final class WebNavigationDelegate: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler {
    private var retryCount = 0
    var onSyncRequested: (() -> Void)?

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        if message.name == "nocapSync" {
            DispatchQueue.main.async { [weak self] in
                self?.onSyncRequested?()
            }
        }
    }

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

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        retryCount = 0
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        scheduleRetry(webView)
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        scheduleRetry(webView)
    }

    private func scheduleRetry(_ webView: WKWebView) {
        guard retryCount < 15 else { return }
        retryCount += 1
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
            if let url = URL(string: "http://127.0.0.1:4747") {
                webView.load(URLRequest(url: url))
            }
        }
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
    private var lastBackendRestart = Date.distantPast

    func applicationDidFinishLaunching(_ notification: Notification) {
        let launchInBackground = CommandLine.arguments.contains("--background")
        setupMainMenu()
        ensureBackendRunning()
        setupStatusBar()
        store.onStatusChange = { [weak self] title in
            self?.statusItem.button?.title = title
        }
        store.onConnectionLost = { [weak self] in
            guard let self = self else { return }
            if Date().timeIntervalSince(self.lastBackendRestart) > 5.0 {
                self.lastBackendRestart = Date()
                DispatchQueue.global(qos: .utility).async {
                    self.ensureBackendRunning()
                }
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) { [weak self] in
            self?.syncAccessibilityStatus()
            self?.store.startPolling()
        }
        if !launchInBackground {
            openDashboardWindow()
        }
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        syncAccessibilityStatus()
    }

    private func syncAccessibilityStatus() {
        let trusted = AXIsProcessTrusted()
        guard let url = URL(string: "http://127.0.0.1:4747/api/setup/app-ax") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["trusted": trusted])
        URLSession.shared.dataTask(with: req).resume()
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

    private func setupMainMenu() {
        let mainMenu = NSMenu()

        // App menu (Settings, Check for Updates, Cmd+Q, Cmd+H)
        let appItem = NSMenuItem()
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "About nocap", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
        appMenu.addItem(withTitle: "Check for Updates…", action: #selector(checkForUpdatesFromMenu), keyEquivalent: "")
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(withTitle: "Settings…", action: #selector(openSettingsFromMenu), keyEquivalent: ",")
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(withTitle: "Hide nocap", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        let hideOthers = appMenu.addItem(withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
        hideOthers.keyEquivalentModifierMask = [.command, .option]
        appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "")
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(withTitle: "Quit nocap", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu
        mainMenu.addItem(appItem)

        // Edit menu (Cmd+C / V / X / A / Z inside WKWebView)
        let editItem = NSMenuItem()
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        let redo = editMenu.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "z")
        redo.keyEquivalentModifierMask = [.command, .shift]
        editMenu.addItem(NSMenuItem.separator())
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu
        mainMenu.addItem(editItem)

        // View menu (Cmd+R reload)
        let viewItem = NSMenuItem()
        let viewMenu = NSMenu(title: "View")
        viewMenu.addItem(withTitle: "Reload", action: #selector(reloadWebView), keyEquivalent: "r")
        viewItem.submenu = viewMenu
        mainMenu.addItem(viewItem)

        // Window menu (Cmd+W close, Cmd+M minimize)
        let windowItem = NSMenuItem()
        let windowMenu = NSMenu(title: "Window")
        windowMenu.addItem(withTitle: "Close Window", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        windowMenu.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowItem.submenu = windowMenu
        mainMenu.addItem(windowItem)

        NSApp.mainMenu = mainMenu
        NSApp.windowsMenu = windowMenu
    }

    @objc private func reloadWebView() {
        webView?.reload()
    }

    @objc private func openSettingsFromMenu() {
        openSettingsInWindow(tab: "general", checkUpdate: false)
    }

    @objc private func checkForUpdatesFromMenu() {
        openSettingsInWindow(tab: "general", checkUpdate: true)
    }

    private func openSettingsInWindow(tab: String, checkUpdate: Bool, attempt: Int = 0) {
        openDashboardWindow()
        let flag = checkUpdate ? "true" : "false"
        let js = "typeof window.__nocapOpenSettings === 'function' ? (window.__nocapOpenSettings('\(tab)', \(flag)), true) : false"
        webView?.evaluateJavaScript(js) { [weak self] result, _ in
            let handled = (result as? Bool) ?? false
            if !handled && attempt < 10 {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
                    self?.openSettingsInWindow(tab: tab, checkUpdate: checkUpdate, attempt: attempt + 1)
                }
            }
        }
    }

    private func setupStatusBar() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        statusItem.button?.image = nil
        statusItem.button?.title = "--%"
        statusItem.button?.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .semibold)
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
                onOpenSettings: { [weak self] in
                    self?.popover.performClose(nil)
                    self?.openSettingsInWindow(tab: "general", checkUpdate: false)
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
            store.fetchSetupStatus()
            store.fetchUpdateStatus()
            popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    private func openDashboardWindow() {
        if let win = mainWindow {
            win.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            if webView?.url == nil, let url = URL(string: "http://127.0.0.1:4747") {
                webView?.load(URLRequest(url: url))
            }
            return
        }

        let config = WKWebViewConfiguration()
        config.userContentController.add(webDelegate, name: "nocapSync")
        webDelegate.onSyncRequested = { [weak self] in
            self?.store.refresh(forceBackend: false)
        }
        let wv = WKWebView(frame: .zero, configuration: config)
        wv.navigationDelegate = webDelegate
        wv.uiDelegate = webDelegate
        if let url = URL(string: "http://127.0.0.1:4747") {
            let req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)
            wv.load(req)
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

    private func isBackendHealthy(timeout: TimeInterval = 0.6) -> Bool {
        guard let url = URL(string: "http://127.0.0.1:4747/api/health") else { return false }
        let sem = DispatchSemaphore(value: 0)
        var alive = false
        var req = URLRequest(url: url)
        req.timeoutInterval = timeout
        URLSession.shared.dataTask(with: req) { _, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode == 200 {
                alive = true
            }
            sem.signal()
        }.resume()
        _ = sem.wait(timeout: .now() + timeout + 0.2)
        return alive
    }

    private func ensureBackendRunning() {
        if isBackendHealthy(timeout: 0.5) { return }

        guard let resDir = Bundle.main.resourceURL else { return }
        let bin = resDir.appendingPathComponent("nocap-server")
        guard FileManager.default.isExecutableFile(atPath: bin.path) else { return }

        let proc = Process()
        proc.executableURL = bin
        proc.currentDirectoryURL = resDir
        var env = ProcessInfo.processInfo.environment
        if AXIsProcessTrusted() {
            env["NOCAP_PARENT_AX"] = "1"
        }
        proc.environment = env
        try? proc.run()
        backendProcess = proc

        // Wait briefly for 127.0.0.1:4747 to bind (usually <50ms now) so WKWebView never hits Connection Refused
        for _ in 0..<25 {
            if isBackendHealthy(timeout: 0.2) {
                return
            }
            Thread.sleep(forTimeInterval: 0.1)
        }
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = AppDelegate()
app.delegate = delegate
app.run()
