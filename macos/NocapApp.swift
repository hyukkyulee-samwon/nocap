import AppKit
import ApplicationServices
import CryptoKit
import SwiftUI
import UserNotifications
import WebKit

struct TRNotificationSessionTarget: Decodable {
    let provider: String
    let session_id: String
    let resume_id: String?
    let cwd: String?
    let bundle_id: String?
    let deep_link_url: String?
    let claude_profile_dir: String?
}

struct TRPendingNotification: Decodable {
    let id: String
    let title: String
    let body: String
    let action: String
    let session_target: TRNotificationSessionTarget?
}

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

struct TRBillingInfo: Decodable {
    let renewal_day: Int?
    let next_renewal_date: String?
    let renewal_source: String?
}

struct TRAccount: Decodable, Identifiable {
    let id: String
    let provider: String
    let label: String
    let email: String?
    let enabled: Bool
    let is_active_local: Bool?
    let has_credentials: Bool?
    let earliest_banked_expiry_hours: Double?
    let billing: TRBillingInfo?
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
    let window_seconds: UInt64?
    let resets_at: String?
}

struct TRBanked: Decodable {
    let id: String
}

private let isoFractionalFormatter: ISO8601DateFormatter = {
    let f = ISO8601DateFormatter()
    f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
    return f
}()

private let isoStandardFormatter: ISO8601DateFormatter = {
    let f = ISO8601DateFormatter()
    f.formatOptions = [.withInternetDateTime]
    return f
}()

func parseISO8601Date(_ raw: String?) -> Date? {
    guard let raw = raw else { return nil }
    return isoFractionalFormatter.date(from: raw) ?? isoStandardFormatter.date(from: raw)
}

func providerShortCode(_ provider: String) -> String {
    switch provider {
    case "codex": return "C"
    case "claude": return "L"
    case "antigravity": return "A"
    default: return ""
    }
}

func isWeeklyWindow(_ win: TRWindow) -> Bool {
    if let s = win.window_seconds, s >= 86_400 {
        return true
    }
    let l = win.label.lowercased()
    return l.contains("weekly") || l.contains("7d")
}

func isSessionWindow(_ win: TRWindow) -> Bool {
    if let s = win.window_seconds, s <= 21_600 {
        return true
    }
    let l = win.label.lowercased()
    return l.contains("5h") || l.contains("session")
}

func formatShortDurationHours(_ hrs: Double) -> String {
    if hrs >= 24 {
        let d = Int(hrs / 24)
        let remH = Int(hrs.truncatingRemainder(dividingBy: 24))
        return "\(d)d\(remH)h"
    } else {
        let h = Int(hrs)
        let m = Int((hrs - Double(h)) * 60)
        return h > 0 ? "\(h)h\(m)m" : "\(max(1, m))m"
    }
}

func sessionWindowBadge(_ acc: TRAccount) -> (pct: Int, resetText: String?)? {
    guard let win = acc.windows.first(where: { isSessionWindow($0) }),
          let rem = win.remaining_percent else {
        return nil
    }
    let pct = Int(rem.rounded().clamped(to: 0...100))
    var resetText: String? = nil
    if let dt = parseISO8601Date(win.resets_at) {
        let hrs = dt.timeIntervalSinceNow / 3600.0
        if hrs > 0 {
            resetText = formatShortDurationHours(hrs)
        }
    }
    return (pct, resetText)
}

func weeklyResetBadge(_ acc: TRAccount) -> String? {
    guard let win = acc.windows.first(where: { isWeeklyWindow($0) }),
          let dt = parseISO8601Date(win.resets_at) else {
        return nil
    }
    let hrs = dt.timeIntervalSinceNow / 3600.0
    guard hrs > 0 else { return nil }
    return formatShortDurationHours(hrs)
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
        let now = Date()
        var candidates: [(hours: Double, provider: String, hasQuota: Bool)] = []

        for acc in dash.accounts where acc.enabled {
            // 1. Weekly resets (7d windows) across all providers
            for win in acc.windows where isWeeklyWindow(win) {
                if let resetDate = parseISO8601Date(win.resets_at) {
                    let hrs = resetDate.timeIntervalSince(now) / 3600.0
                    if hrs > 0 {
                        let rem = win.remaining_percent ?? 100.0
                        candidates.append((hours: hrs, provider: acc.provider, hasQuota: rem > 5.0))
                    }
                }
            }
            // 2. Banked Reset expiries compete fairly on actual time remaining
            if let bankedH = acc.earliest_banked_expiry_hours, bankedH > 0 {
                candidates.append((hours: bankedH, provider: acc.provider, hasQuota: true))
            }
        }

        // Prefer the soonest upcoming weekly reset or banked expiry that still has quota to burn;
        // if every weekly window is already exhausted, fall back to the soonest recovery reset.
        let activeCandidates = candidates.filter { $0.hasQuota }
        let primaryBest = (activeCandidates.isEmpty ? candidates : activeCandidates)
            .min(by: { $0.hours < $1.hours })

        // Final fallback: soonest active session (5h) reset if no weekly/banked timers exist
        var fallbackBest: (hours: Double, provider: String)? = nil
        if primaryBest == nil {
            for acc in dash.accounts where acc.enabled {
                for win in acc.windows {
                    if let resetDate = parseISO8601Date(win.resets_at) {
                        let hrs = resetDate.timeIntervalSince(now) / 3600.0
                        if hrs > 0, (fallbackBest == nil || hrs < fallbackBest!.hours) {
                            fallbackBest = (hours: hrs, provider: acc.provider)
                        }
                    }
                }
            }
        }

        if let best = primaryBest.map({ ($0.hours, $0.provider) }) ?? fallbackBest {
            let h = best.0
            let tag = providerShortCode(best.1)
            let tagPrefix = tag.isEmpty ? "" : "\(tag) "
            if h >= 24 {
                let d = Int(h / 24)
                let remH = Int(h.truncatingRemainder(dividingBy: 24))
                return "\(prefix)\(tagPrefix)\(d)d\(remH)h"
            } else {
                let hrs = Int(h)
                let mins = Int((h - Double(hrs)) * 60)
                return "\(prefix)\(tagPrefix)\(hrs)h\(mins)m"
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
    private var latestRequestID: UInt64 = 0
    private var inFlightRegularRefresh = false
    private var inFlightForceRefresh = false
    private var pendingRegularRefresh = false

    func startPolling() {
        timer?.invalidate()
        refresh(forceBackend: false)
        fetchSetupStatus()
        fetchUpdateStatus()
        timer = Timer.scheduledTimer(withTimeInterval: 30, repeats: true) { [weak self] _ in
            self?.refresh(forceBackend: false)
        }
    }

    func stopPolling() {
        timer?.invalidate()
        timer = nil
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
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove(charactersIn: "/")
        guard let encoded = id.addingPercentEncoding(withAllowedCharacters: allowed),
              let url = URL(string: "http://127.0.0.1:4747/api/accounts/\(encoded)/activate-codex") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        URLSession.shared.dataTask(with: req) { [weak self] _, _, _ in
            DispatchQueue.main.async {
                self?.refresh(forceBackend: false)
            }
        }.resume()
    }

    func setMenuBarMode(_ mode: String) {
        guard let url = URL(string: "http://127.0.0.1:4747/api/prefs") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "PATCH"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["menu_bar_mode": mode])
        URLSession.shared.dataTask(with: req) { [weak self] _, _, _ in
            DispatchQueue.main.async {
                self?.refresh(forceBackend: false)
            }
        }.resume()
    }

    func refresh(forceBackend: Bool) {
        if !forceBackend {
            if inFlightForceRefresh {
                return
            }
            if inFlightRegularRefresh {
                pendingRegularRefresh = true
                return
            }
            inFlightRegularRefresh = true
        } else {
            inFlightForceRefresh = true
        }
        latestRequestID &+= 1
        let requestID = latestRequestID
        loading = true
        let endpoint = forceBackend ? "http://127.0.0.1:4747/api/refresh" : "http://127.0.0.1:4747/api/dashboard"
        guard let url = URL(string: endpoint) else {
            if forceBackend {
                inFlightForceRefresh = false
            } else {
                inFlightRegularRefresh = false
            }
            loading = false
            return
        }
        var req = URLRequest(url: url)
        req.httpMethod = forceBackend ? "POST" : "GET"
        req.timeoutInterval = forceBackend ? 60 : 12

        URLSession.shared.dataTask(with: req) { [weak self] data, _, err in
            // Decode off the main thread so 30s background polls never stall UI responsiveness
            let decodedResult: Result<TRDashboard, Error>? = {
                if let err = err { return .failure(err) }
                guard let data = data else { return nil }
                return Result { try JSONDecoder().decode(TRDashboard.self, from: data) }
            }()
            DispatchQueue.main.async {
                guard let self = self else { return }
                if forceBackend {
                    self.inFlightForceRefresh = false
                } else {
                    self.inFlightRegularRefresh = false
                }
                let shouldFollowUp = self.pendingRegularRefresh && !self.inFlightForceRefresh
                if shouldFollowUp {
                    self.pendingRegularRefresh = false
                }
                if requestID == self.latestRequestID {
                    self.loading = false
                    if let decodedResult = decodedResult {
                        switch decodedResult {
                        case .success(let decoded):
                            self.dashboard = decoded
                            self.errorText = nil
                            self.onStatusChange?(formatMenuBarTitle(decoded))
                        case .failure(let error):
                            if let nsErr = err as NSError? {
                                self.errorText = error.localizedDescription
                                if !forceBackend || nsErr.code != NSURLErrorTimedOut {
                                    self.onStatusChange?("--%")
                                    self.onConnectionLost?()
                                }
                            } else {
                                self.errorText = "Parse error"
                            }
                        }
                    }
                }
                if shouldFollowUp {
                    self.refresh(forceBackend: false)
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

        // Rounded Teenage Engineering / Braun VU meter bezel
        let frame = NSBezierPath(roundedRect: NSRect(x: 1.25, y: 1.75, width: 13.5, height: 12.5), xRadius: 3.1, yRadius: 3.1)
        frame.lineWidth = 1.4
        color.setStroke()
        frame.stroke()

        // Upper scale arc (upper-left 220° -> upper-right 320° in flipped coords)
        let arc = NSBezierPath()
        arc.lineWidth = 1.1
        arc.lineCapStyle = .round
        arc.appendArc(withCenter: NSPoint(x: 8.0, y: 11.4), radius: 6.1, startAngle: 222, endAngle: 294, clockwise: false)
        color.withAlphaComponent(0.75).setStroke()
        arc.stroke()

        // Bold redline zone segment on the right end of the arc
        let redline = NSBezierPath()
        redline.lineWidth = 2.0
        redline.lineCapStyle = .butt
        redline.appendArc(withCenter: NSPoint(x: 8.0, y: 11.4), radius: 6.1, startAngle: 296, endAngle: 322, clockwise: false)
        color.setStroke()
        redline.stroke()

        // Needle pushed past redline ("no cap")
        let needle = NSBezierPath()
        needle.lineWidth = 1.55
        needle.lineCapStyle = .round
        needle.move(to: NSPoint(x: 8.0, y: 11.3))
        needle.line(to: NSPoint(x: 12.4, y: 5.7))
        color.setStroke()
        needle.stroke()

        // Center pivot cap
        color.setFill()
        NSBezierPath(ovalIn: NSRect(x: 6.55, y: 9.85, width: 2.9, height: 2.9)).fill()
        return true
    }
    img.isTemplate = true
    return img
}

struct NocapLogoBadge: View {
    var size: CGFloat = 18

    private static let appIconImage: NSImage? = {
        if let bundled = Bundle.main.image(forResource: NSImage.Name("AppIcon")) {
            return bundled
        }
        return NSApp.applicationIconImage
    }()

    var body: some View {
        if let nsImage = Self.appIconImage {
            Image(nsImage: nsImage)
                .resizable()
                .interpolation(.high)
                .aspectRatio(contentMode: .fit)
                .frame(width: size, height: size)
        } else {
            RoundedRectangle(cornerRadius: size * 0.24)
                .fill(Color(red: 0.16, green: 0.16, blue: 0.17))
                .frame(width: size, height: size)
        }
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
                        if let first = incidents.first, let u = URL(string: first.url),
                           (u.scheme == "https" || u.scheme == "http") {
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
                            let sess = sessionWindowBadge(acc)
                            let wkReset = weeklyResetBadge(acc)
                            VStack(alignment: .leading, spacing: 5) {
                                HStack(spacing: 8) {
                                    Circle()
                                        .fill(providerColor(acc.provider))
                                        .frame(width: 6, height: 6)
                                    VStack(alignment: .leading, spacing: 2) {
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
                                        HStack(spacing: 6) {
                                            Text(acc.token_estimate.tier_label)
                                                .font(.system(size: 10, design: .monospaced))
                                                .foregroundColor(.secondary)
                                                .lineLimit(1)
                                            if let s = sess {
                                                Text("5h \(s.pct)%\(s.resetText.map { " · \($0)" } ?? "")")
                                                    .font(.system(size: 9.5, weight: s.pct <= 20 ? .bold : .medium, design: .monospaced))
                                                    .foregroundColor(
                                                        s.pct <= 15
                                                            ? Color(red: 0.86, green: 0.15, blue: 0.15)
                                                            : s.pct <= 35
                                                                ? Color(red: 0.85, green: 0.47, blue: 0.02)
                                                                : .secondary
                                                    )
                                                    .lineLimit(1)
                                            } else if let wk = wkReset {
                                                Text("Wk \(wk)")
                                                    .font(.system(size: 9.5, design: .monospaced))
                                                    .foregroundColor(.secondary)
                                                    .lineLimit(1)
                                            }
                                        }
                                    }
                                    Spacer()
                                    if acc.provider == "codex" && acc.is_active_local != true && acc.has_credentials == true {
                                        Button("CLI Switch") {
                                            store.activateCodexAccount(id: acc.id)
                                        }
                                        .font(.system(size: 9.5, weight: .semibold))
                                        .buttonStyle(.bordered)
                                        .controlSize(.mini)
                                        .help("Switch ~/.codex/auth.json for Codex CLI (restart Codex App to reload; separate from ChatGPT.app login)")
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

            // Quick Menu Bar Display Mode Switcher
            HStack(spacing: 4) {
                let currentMode = store.dashboard?.menu_bar_mode ?? "overall"
                let modes: [(String, String)] = [
                    ("overall", "All %"),
                    ("providers", "C·L·A"),
                    ("cook_first", "#1"),
                    ("urgent_reset", "Timer"),
                ]
                ForEach(modes, id: \.0) { modeId, title in
                    Button(action: { store.setMenuBarMode(modeId) }) {
                        Text(title)
                            .font(.system(size: 10, weight: currentMode == modeId ? .bold : .medium, design: .monospaced))
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 4)
                            .background(
                                RoundedRectangle(cornerRadius: 5)
                                    .fill(currentMode == modeId ? Color.accentColor.opacity(0.18) : Color.primary.opacity(0.04))
                            )
                            .foregroundColor(currentMode == modeId ? .primary : .secondary)
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)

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

final class GoogleBillingSyncController: NSObject, WKNavigationDelegate, WKUIDelegate, NSWindowDelegate {
    let accountId: String
    let email: String?
    let interactive: Bool
    var onFinished: (([String: Any]?) -> Void)?

    private var window: NSWindow?
    private var statusLabel: NSTextField?
    private var webView: WKWebView?
    private var pollTimer: Timer?
    private var timeoutWorkItem: DispatchWorkItem?
    private var isCompleted = false
    private var inFlightParse = false
    private var notFoundChecks = 0
    private var triedGoogleOneFallback = false

    init(accountId: String, email: String?, interactive: Bool) {
        self.accountId = accountId
        self.email = email?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.interactive = interactive
        super.init()
    }

    private static func dataStoreUUID(for key: String) -> UUID {
        let digest = Array(SHA256.hash(data: Data("nocap-google-billing:\(key.lowercased())".utf8)))
        var bytes = Array(digest.prefix(16))
        bytes[6] = (bytes[6] & 0x0F) | 0x50
        bytes[8] = (bytes[8] & 0x3F) | 0x80
        return UUID(uuid: (
            bytes[0], bytes[1], bytes[2], bytes[3],
            bytes[4], bytes[5], bytes[6], bytes[7],
            bytes[8], bytes[9], bytes[10], bytes[11],
            bytes[12], bytes[13], bytes[14], bytes[15]
        ))
    }

    func start() {
        let config = WKWebViewConfiguration()
        config.preferences.javaScriptCanOpenWindowsAutomatically = true
        let storeKey = (email?.isEmpty == false ? email! : accountId)
        if #available(macOS 14.0, *) {
            config.websiteDataStore = WKWebsiteDataStore(forIdentifier: Self.dataStoreUUID(for: storeKey))
        }

        let wv = WKWebView(frame: NSRect(x: 0, y: 0, width: 540, height: 640), configuration: config)
        wv.customUserAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15"
        wv.navigationDelegate = self
        wv.uiDelegate = self
        self.webView = wv

        if interactive {
            let container = NSView(frame: NSRect(x: 0, y: 0, width: 540, height: 684))
            let banner = NSView(frame: NSRect(x: 0, y: 640, width: 540, height: 44))
            banner.wantsLayer = true
            banner.layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
            banner.autoresizingMask = [.width, .minYMargin]

            let label = NSTextField(labelWithString: bannerInitialText())
            label.font = NSFont.systemFont(ofSize: 12, weight: .medium)
            label.textColor = NSColor.labelColor
            label.lineBreakMode = .byTruncatingTail
            label.frame = NSRect(x: 14, y: 12, width: 512, height: 20)
            label.autoresizingMask = [.width]
            banner.addSubview(label)
            self.statusLabel = label

            wv.frame = NSRect(x: 0, y: 0, width: 540, height: 640)
            wv.autoresizingMask = [.width, .height]
            container.addSubview(wv)
            container.addSubview(banner)

            let win = NSWindow(
                contentRect: NSRect(x: 0, y: 0, width: 540, height: 684),
                styleMask: [.titled, .closable, .resizable],
                backing: .buffered,
                defer: false
            )
            win.minSize = NSSize(width: 440, height: 520)
            let emailSuffix = (email?.isEmpty == false) ? " — \(email!)" : ""
            win.title = "Google 구독 결제일 자동 인식\(emailSuffix)"
            win.center()
            win.isReleasedWhenClosed = false
            win.delegate = self
            win.contentView = container
            win.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            self.window = win
        } else {
            let timeout = DispatchWorkItem { [weak self] in
                self?.finish(result: nil)
            }
            self.timeoutWorkItem = timeout
            DispatchQueue.main.asyncAfter(deadline: .now() + 18.0, execute: timeout)
        }

        let targetPlay = "https://play.google.com/store/account/subscriptions?hl=en"
        let initialURLString: String
        if interactive, let em = email, !em.isEmpty,
           let encEmail = em.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed),
           let encCont = targetPlay.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) {
            initialURLString = "https://accounts.google.com/AccountChooser?Email=\(encEmail)&continue=\(encCont)"
        } else {
            initialURLString = targetPlay
        }
        if let url = URL(string: initialURLString) {
            wv.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20))
        }

        pollTimer = Timer.scheduledTimer(withTimeInterval: 1.3, repeats: true) { [weak self] _ in
            self?.inspectCurrentPageIfReady()
        }
    }

    private func bannerInitialText() -> String {
        if let em = email, !em.isEmpty {
            return "🔐 \(em) 계정으로 로그인하면 결제일을 자동으로 읽어 창이 닫힙니다"
        }
        return "🔐 Google 계정으로 로그인하면 결제일을 자동으로 읽어 창이 닫힙니다"
    }

    func windowWillClose(_ notification: Notification) {
        if !isCompleted {
            finish(result: nil)
        }
    }

    func cancel() {
        finish(result: nil)
    }

    deinit {
        pollTimer?.invalidate()
        timeoutWorkItem?.cancel()
    }

    private func finish(result: [String: Any]?) {
        guard !isCompleted else { return }
        isCompleted = true
        pollTimer?.invalidate()
        pollTimer = nil
        timeoutWorkItem?.cancel()
        timeoutWorkItem = nil
        webView?.stopLoading()
        webView?.navigationDelegate = nil
        webView?.uiDelegate = nil
        let win = window
        window = nil
        webView = nil
        if let win = win {
            win.delegate = nil
            win.orderOut(nil)
            win.close()
        }
        let cb = onFinished
        onFinished = nil
        cb?(result)
    }

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if navigationAction.targetFrame == nil {
            webView.load(navigationAction.request)
        }
        return nil
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.cancel)
            return
        }
        let scheme = url.scheme?.lowercased() ?? ""
        let host = url.host?.lowercased() ?? ""
        if !interactive && host.contains("accounts.google.com") {
            // Silent background sync must never hang on login screen when unauthenticated
            decisionHandler(.cancel)
            DispatchQueue.main.async { [weak self] in
                self?.finish(result: nil)
            }
            return
        }
        if scheme == "https" || url.absoluteString == "about:blank" {
            decisionHandler(.allow)
        } else {
            decisionHandler(.cancel)
        }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        let host = webView.url?.host?.lowercased() ?? ""
        if host.contains("accounts.google.com") {
            statusLabel?.stringValue = bannerInitialText()
        } else if host.contains("play.google.com") || host.contains("one.google.com") {
            statusLabel?.stringValue = "🔎 Google 정기 결제 내역에서 결제일을 읽는 중..."
            inspectCurrentPageIfReady()
        }
    }

    private func inspectCurrentPageIfReady() {
        guard !isCompleted, !inFlightParse, let wv = webView else { return }
        let host = wv.url?.host?.lowercased() ?? ""
        guard host == "play.google.com" || host == "one.google.com" else { return }

        let script = """
        (() => {
          const emailEl = document.querySelector('button[aria-label*="@"], a[aria-label*="@"]');
          const emailLabel = emailEl ? (emailEl.getAttribute('aria-label') || '') : '';
          const rows = Array.from(document.querySelectorAll("tr, [role='row'], [role='dialog'], [role='listitem']"))
            .map(el => (el.innerText || '').trim())
            .filter(Boolean)
            .slice(0, 40);
          const bodyText = document.body ? (document.body.innerText || '').slice(0, 12000) : '';
          return {
            ready: document.readyState || '',
            hasSignInLink: Boolean(document.querySelector('a[href*="ServiceLogin"], a[href*="accounts.google.com/v3/signin"]')) && !emailLabel,
            emailLabel,
            rows,
            bodyText
          };
        })()
        """
        inFlightParse = true
        wv.evaluateJavaScript(script) { [weak self] value, _ in
            guard let self = self, !self.isCompleted else { return }
            guard let dict = value as? [String: Any] else {
                self.inFlightParse = false
                return
            }
            let hasSignIn = (dict["hasSignInLink"] as? Bool) ?? false
            if hasSignIn {
                self.inFlightParse = false
                if !self.interactive {
                    self.finish(result: nil)
                } else if let signInURL = URL(string: "https://accounts.google.com/ServiceLogin?continue=https%3A%2F%2Fplay.google.com%2Fstore%2Faccount%2Fsubscriptions%3Fhl%3Den") {
                    wv.load(URLRequest(url: signInURL))
                }
                return
            }

            let ready = (dict["ready"] as? String) ?? ""
            let emailLabel = (dict["emailLabel"] as? String) ?? ""
            let rows = (dict["rows"] as? [String]) ?? []
            let bodyText = (dict["bodyText"] as? String) ?? ""
            self.submitExtractedBilling(ready: ready, emailLabel: emailLabel, rows: rows, bodyText: bodyText)
        }
    }

    private func submitExtractedBilling(ready: String, emailLabel: String, rows: [String], bodyText: String) {
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove(charactersIn: "/")
        guard let encodedId = accountId.addingPercentEncoding(withAllowedCharacters: allowed),
              let url = URL(string: "http://127.0.0.1:4747/api/accounts/\(encodedId)/google-billing-parse") else {
            inFlightParse = false
            return
        }
        let payload: [String: Any] = [
            "rows": rows,
            "body_text": bodyText,
            "detected_email": emailLabel,
            "force_override_manual": interactive
        ]
        var req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 4.0)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: payload)

        URLSession.shared.dataTask(with: req) { [weak self] data, resp, _ in
            DispatchQueue.main.async {
                guard let self = self, !self.isCompleted else { return }
                self.inFlightParse = false
                guard let http = resp as? HTTPURLResponse, http.statusCode == 200,
                      let data = data,
                      let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                      let status = obj["status"] as? String else {
                    return
                }

                if status == "matched" {
                    let iso = (obj["next_renewal_date"] as? String) ?? ""
                    self.statusLabel?.stringValue = "✅ 결제일 자동 연동 완료! (\(iso))"
                    DispatchQueue.main.asyncAfter(deadline: .now() + (self.interactive ? 0.35 : 0.0)) {
                        self.finish(result: obj)
                    }
                } else if status == "email_mismatch" {
                    let expected = (obj["expected_email"] as? String) ?? ""
                    let detected = (obj["detected_email"] as? String) ?? ""
                    if !self.interactive {
                        self.finish(result: nil)
                    } else {
                        self.statusLabel?.stringValue = "⚠️ 현재 \(detected) 로그인됨 — 우측 상단에서 \(expected) 계정을 선택해 주세요"
                    }
                } else if ready == "complete" {
                    self.notFoundChecks += 1
                    if !self.triedGoogleOneFallback && self.notFoundChecks >= 3 {
                        self.triedGoogleOneFallback = true
                        self.notFoundChecks = 0
                        if let fallbackURL = URL(string: "https://one.google.com/settings?hl=en") {
                            self.webView?.load(URLRequest(url: fallbackURL))
                        }
                    } else if self.triedGoogleOneFallback && self.notFoundChecks >= 4 {
                        if !self.interactive {
                            self.finish(result: nil)
                        } else {
                            self.statusLabel?.stringValue = "ℹ️ 이 계정에서 활성 Google AI / Google One 정기 결제를 찾지 못했습니다"
                        }
                    }
                }
            }
        }.resume()
    }
}

final class WebNavigationDelegate: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler {
    private var retryCount = 0
    private var healAttempts = 0
    var onSyncRequested: (() -> Void)?
    var onGoogleBillingRequested: ((String, String?, Bool) -> Void)?
    var onBackendBroken: ((@escaping () -> Void) -> Void)?

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        if message.name == "nocapSync" {
            DispatchQueue.main.async { [weak self] in
                self?.onSyncRequested?()
            }
        } else if message.name == "nocapGoogleBilling" {
            guard let body = message.body as? [String: Any],
                  let accountId = body["accountId"] as? String,
                  !accountId.isEmpty else { return }
            let email = body["email"] as? String
            let interactive = (body["interactive"] as? Bool) ?? true
            DispatchQueue.main.async { [weak self] in
                self?.onGoogleBillingRequested?(accountId, email, interactive)
            }
        }
    }

    private func openSafeExternalURL(_ url: URL) {
        guard let scheme = url.scheme?.lowercased(), scheme == "https" || scheme == "http" else {
            return
        }
        NSWorkspace.shared.open(url)
    }

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if let url = navigationAction.request.url {
            openSafeExternalURL(url)
        }
        return nil
    }

    func webView(
        _ webView: WKWebView,
        runJavaScriptAlertPanelWithMessage message: String,
        initiatedByFrame frame: WKFrameInfo,
        completionHandler: @escaping () -> Void
    ) {
        let alert = NSAlert()
        alert.messageText = "nocap"
        alert.informativeText = message
        alert.alertStyle = .informational
        alert.addButton(withTitle: "OK")
        if let win = webView.window {
            alert.beginSheetModal(for: win) { _ in completionHandler() }
        } else {
            alert.runModal()
            completionHandler()
        }
    }

    func webView(
        _ webView: WKWebView,
        runJavaScriptConfirmPanelWithMessage message: String,
        initiatedByFrame frame: WKFrameInfo,
        completionHandler: @escaping (Bool) -> Void
    ) {
        let alert = NSAlert()
        alert.messageText = "nocap"
        alert.informativeText = message
        alert.alertStyle = .informational
        alert.addButton(withTitle: "OK")
        alert.addButton(withTitle: "Cancel")
        if let win = webView.window {
            alert.beginSheetModal(for: win) { response in
                completionHandler(response == .alertFirstButtonReturn)
            }
        } else {
            let response = alert.runModal()
            completionHandler(response == .alertFirstButtonReturn)
        }
    }

    func webView(
        _ webView: WKWebView,
        runJavaScriptTextInputPanelWithPrompt prompt: String,
        defaultText: String?,
        initiatedByFrame frame: WKFrameInfo,
        completionHandler: @escaping (String?) -> Void
    ) {
        let alert = NSAlert()
        alert.messageText = "nocap"
        alert.informativeText = prompt
        alert.addButton(withTitle: "OK")
        alert.addButton(withTitle: "Cancel")
        let input = NSTextField(frame: NSRect(x: 0, y: 0, width: 280, height: 24))
        input.stringValue = defaultText ?? ""
        alert.accessoryView = input
        if let win = webView.window {
            alert.beginSheetModal(for: win) { response in
                completionHandler(response == .alertFirstButtonReturn ? input.stringValue : nil)
            }
        } else {
            let response = alert.runModal()
            completionHandler(response == .alertFirstButtonReturn ? input.stringValue : nil)
        }
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        guard let url = navigationAction.request.url else {
            decisionHandler(.cancel)
            return
        }
        if url.absoluteString == "about:blank" {
            decisionHandler(.allow)
            return
        }
        let scheme = url.scheme?.lowercased() ?? ""
        let host = url.host?.lowercased() ?? ""
        let isLocalNocap = scheme == "http"
            && (host == "127.0.0.1" || host == "localhost")
            && url.port == 4747
        if isLocalNocap {
            decisionHandler(.allow)
            return
        }
        if scheme == "https" || scheme == "http" {
            openSafeExternalURL(url)
        }
        decisionHandler(.cancel)
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationResponse: WKNavigationResponse,
        decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void
    ) {
        if navigationResponse.isForMainFrame,
           let http = navigationResponse.response as? HTTPURLResponse,
           let host = http.url?.host,
           (host == "127.0.0.1" || host == "localhost"),
           http.statusCode >= 400,
           healAttempts < 3 {
            healAttempts += 1
            decisionHandler(.cancel)
            if let heal = onBackendBroken {
                heal {
                    DispatchQueue.main.async {
                        if let url = URL(string: "http://127.0.0.1:4747") {
                            let req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)
                            webView.load(req)
                        }
                    }
                }
            } else {
                scheduleRetry(webView)
            }
            return
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        retryCount = 0
        healAttempts = 0
    }

    private func isBenignCancelError(_ error: Error) -> Bool {
        let ns = error as NSError
        return ns.code == NSURLErrorCancelled
            || (ns.domain == "WebKitErrorDomain" && ns.code == 102)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        if isBenignCancelError(error) { return }
        scheduleRetry(webView)
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        if isBenignCancelError(error) { return }
        scheduleRetry(webView)
    }

    private func scheduleRetry(_ webView: WKWebView) {
        guard retryCount < 15 else { return }
        retryCount += 1
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self, weak webView] in
            guard let _ = self, let webView = webView else { return }
            if let url = URL(string: "http://127.0.0.1:4747") {
                let req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)
                webView.load(req)
            }
        }
    }
}

// MARK: - AppDelegate

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, UNUserNotificationCenterDelegate {
    private var statusItem: NSStatusItem!
    private var popover: NSPopover!
    private var mainWindow: NSWindow?
    private var webView: WKWebView?
    private let webDelegate = WebNavigationDelegate()
    private let store = RadarStore()
    private let backendQueue = DispatchQueue(label: "local.nocap.backend")
    private var backendProcess: Process?
    private var lastBackendRestart = Date.distantPast
    private var notificationTimer: Timer?
    private var activeGoogleBillingSyncs: [String: GoogleBillingSyncController] = [:]
    private var lastSilentGoogleBillingSync: [String: Date] = [:]
    private var suppressReopenUntil = Date.distantPast
    private var pendingReopenWorkItem: DispatchWorkItem?
    private var pendingFocusWorkItems: [DispatchWorkItem] = []
    private var isDrainingNotifications = false

    private var canUseUserNotifications: Bool {
        Bundle.main.bundleURL.pathExtension == "app" && Bundle.main.bundleIdentifier != nil
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let launchInBackground = CommandLine.arguments.contains("--background")
        terminateDuplicateInstances()
        setupMainMenu()
        setupNativeNotifications()
        setupStatusBar()
        store.onStatusChange = { [weak self] title in
            self?.statusItem.button?.title = title
        }
        store.onConnectionLost = { [weak self] in
            guard let self = self else { return }
            self.backendQueue.async {
                if Date().timeIntervalSince(self.lastBackendRestart) > 5.0 {
                    self.lastBackendRestart = Date()
                    self.ensureBackendRunningLocked(forceRestart: false)
                }
            }
        }
        if !launchInBackground {
            openDashboardWindow()
        }
        backendQueue.async { [weak self] in
            guard let self = self else { return }
            self.ensureBackendRunningLocked(forceRestart: false)
            DispatchQueue.main.async {
                self.syncAccessibilityStatus()
                self.store.startPolling()
                self.drainPendingNotifications()
                if let wv = self.webView, let url = URL(string: "http://127.0.0.1:4747") {
                    let req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)
                    wv.load(req)
                }
            }
        }
        notificationTimer = Timer.scheduledTimer(withTimeInterval: 3.0, repeats: true) { [weak self] _ in
            self?.drainPendingNotifications()
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 8.0) { [weak self] in
            self?.maybeRunSilentGoogleBillingSync()
        }
        Timer.scheduledTimer(withTimeInterval: 3600.0, repeats: true) { [weak self] _ in
            self?.maybeRunSilentGoogleBillingSync()
        }
    }

    private func startGoogleBillingSync(accountId: String, email: String?, interactive: Bool) {
        if let existing = activeGoogleBillingSyncs[accountId] {
            if !interactive {
                return
            }
            existing.onFinished = nil
            existing.cancel()
            activeGoogleBillingSyncs.removeValue(forKey: accountId)
        }

        let controller = GoogleBillingSyncController(accountId: accountId, email: email, interactive: interactive)
        activeGoogleBillingSyncs[accountId] = controller
        controller.onFinished = { [weak self, weak controller] matched in
            DispatchQueue.main.async {
                guard let self = self else { return }
                if let controller = controller, self.activeGoogleBillingSyncs[accountId] === controller {
                    self.activeGoogleBillingSyncs.removeValue(forKey: accountId)
                }
                var payload: [String: Any] = matched ?? ["status": "cancelled", "account_id": accountId]
                if payload["account_id"] == nil {
                    payload["account_id"] = accountId
                }
                if matched != nil {
                    self.store.refresh(forceBackend: false)
                }
                if let data = try? JSONSerialization.data(withJSONObject: payload),
                   let jsonStr = String(data: data, encoding: .utf8) {
                    let js = "typeof window.__nocapOnGoogleBillingSynced === 'function' && window.__nocapOnGoogleBillingSynced(\(jsonStr));"
                    self.webView?.evaluateJavaScript(js, completionHandler: nil)
                }
            }
        }
        controller.start()
    }

    private func maybeRunSilentGoogleBillingSync() {
        guard let dash = store.dashboard else { return }
        let now = Date()
        for acc in dash.accounts where acc.enabled && acc.provider == "antigravity" {
            let src = acc.billing?.renewal_source ?? ""
            if src == "manual" { continue }
            if let last = lastSilentGoogleBillingSync[acc.id], now.timeIntervalSince(last) < 12 * 3600 {
                continue
            }
            lastSilentGoogleBillingSync[acc.id] = now
            startGoogleBillingSync(accountId: acc.id, email: acc.email, interactive: false)
        }
    }

    private func setupNativeNotifications() {
        guard canUseUserNotifications else { return }
        let center = UNUserNotificationCenter.current()
        center.delegate = self
        let updateBtn = UNNotificationAction(
            identifier: "OPEN_UPDATE",
            title: "Open Update Settings",
            options: [.foreground]
        )
        let updateCategory = UNNotificationCategory(
            identifier: "NOCAP_UPDATE",
            actions: [updateBtn],
            intentIdentifiers: [],
            options: []
        )
        let openInNocapBtn = UNNotificationAction(
            identifier: "OPEN_IN_NOCAP",
            title: "nocap에서 보기",
            options: [.foreground]
        )
        let sessionCategory = UNNotificationCategory(
            identifier: "NOCAP_SESSION",
            actions: [openInNocapBtn],
            intentIdentifiers: [],
            options: []
        )
        center.setNotificationCategories([updateCategory, sessionCategory])
        center.requestAuthorization(options: [.alert, .sound, .badge]) { _, _ in }
    }

    private func drainPendingNotifications() {
        guard canUseUserNotifications, !isDrainingNotifications else { return }
        guard let url = URL(string: "http://127.0.0.1:4747/api/notifications/drain") else { return }
        isDrainingNotifications = true
        var req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 2.0)
        req.timeoutInterval = 2.0
        URLSession.shared.dataTask(with: req) { [weak self] data, resp, _ in
            defer {
                DispatchQueue.main.async {
                    self?.isDrainingNotifications = false
                }
            }
            guard let self = self, self.canUseUserNotifications,
                  let http = resp as? HTTPURLResponse,
                  http.statusCode == 200,
                  let data = data,
                  let items = try? JSONDecoder().decode([TRPendingNotification].self, from: data),
                  !items.isEmpty else { return }

            let center = UNUserNotificationCenter.current()
            // Preserve per-session `open_session_chat` actions so clicking any "✅ 작업 완료" banner
            // always jumps directly to that conversation in Codex / Claude / Antigravity!
            let openSessionsOnly = items.filter { $0.action == "open_sessions" }
            let latestOpenSessionsID = openSessionsOnly.last?.id
            for item in items where item.action != "open_sessions" || item.id == latestOpenSessionsID {
                let content = UNMutableNotificationContent()
                let effectiveAction = item.action
                content.title = item.title
                content.body = item.body
                content.sound = .default
                var userInfo: [AnyHashable: Any] = ["action": effectiveAction]
                if effectiveAction == "open_session_chat", let target = item.session_target {
                    userInfo["provider"] = target.provider
                    userInfo["session_id"] = target.session_id
                    if let rid = target.resume_id, !rid.isEmpty {
                        userInfo["resume_id"] = rid
                    }
                    if let cwd = target.cwd, !cwd.isEmpty {
                        userInfo["cwd"] = cwd
                    }
                    if let bid = target.bundle_id, !bid.isEmpty {
                        userInfo["bundle_id"] = bid
                    }
                    if let dl = target.deep_link_url, !dl.isEmpty {
                        userInfo["deep_link_url"] = dl
                    }
                    if let profileDir = target.claude_profile_dir, !profileDir.isEmpty {
                        userInfo["claude_profile_dir"] = profileDir
                    }
                    content.categoryIdentifier = "NOCAP_SESSION"
                } else if effectiveAction == "open_update" {
                    content.categoryIdentifier = "NOCAP_UPDATE"
                }
                content.userInfo = userInfo
                let req = UNNotificationRequest(
                    identifier: item.id,
                    content: content,
                    trigger: nil
                )
                center.add(req, withCompletionHandler: nil)
            }
        }.resume()
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .sound])
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let userInfo = response.notification.request.content.userInfo
        let action = userInfo["action"] as? String ?? "open_dashboard"
        let actionId = response.actionIdentifier
        let isDirectChatJump = (action == "open_session_chat" && actionId != "OPEN_IN_NOCAP")
        if isDirectChatJump {
            // Block AppKit's automatic kAEReopenApplication / window raise from popping open nocap!
            suppressReopenUntil = Date().addingTimeInterval(1.5)
            pendingReopenWorkItem?.cancel()
            pendingReopenWorkItem = nil
        }

        DispatchQueue.main.async { [weak self] in
            guard let self = self else {
                completionHandler()
                return
            }
            if isDirectChatJump {
                self.pendingReopenWorkItem?.cancel()
                self.pendingReopenWorkItem = nil
                if let win = self.mainWindow, win.isVisible {
                    win.orderBack(nil)
                }
                self.openSessionChatInNativeApp(userInfo: userInfo, completion: completionHandler)
            } else if actionId == "OPEN_UPDATE" || action == "open_update" {
                self.openSettingsInWindow(tab: "general", checkUpdate: true)
                completionHandler()
            } else if action == "open_sessions" || actionId == "OPEN_IN_NOCAP" {
                self.openDashboardWindow()
                self.openSessionsWithRetry(attempt: 0)
                completionHandler()
            } else {
                self.openDashboardWindow()
                completionHandler()
            }
        }
    }

    private static func extractCodexUUID(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if UUID(uuidString: trimmed) != nil {
            return trimmed.lowercased()
        }
        if trimmed.count > 37 {
            let suffix = String(trimmed.suffix(36))
            if UUID(uuidString: suffix) != nil {
                return suffix.lowercased()
            }
        }
        return nil
    }

    private func cancelPendingFocusWorkItems() {
        for item in pendingFocusWorkItems {
            item.cancel()
        }
        pendingFocusWorkItems.removeAll()
    }

    private func focusTargetBundleApp(_ bundleId: String) {
        for app in NSRunningApplication.runningApplications(withBundleIdentifier: bundleId) {
            if #available(macOS 14.0, *) {
                NSApp.yieldActivation(to: app)
                app.activate(options: [.activateAllWindows])
            } else {
                app.activate(options: [.activateAllWindows, .activateIgnoringOtherApps])
            }
        }
        if mainWindow?.isVisible != true {
            NSApp.hide(nil)
        } else {
            mainWindow?.orderBack(nil)
        }
    }

    private func schedulePostLaunchFocus(_ bundleId: String) {
        cancelPendingFocusWorkItems()
        for delay in [0.15, 0.42] {
            let item = DispatchWorkItem { [weak self] in
                self?.focusTargetBundleApp(bundleId)
            }
            pendingFocusWorkItems.append(item)
            DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: item)
        }
    }

    /// Focuses exactly one process. Used when several `Claude.app` instances (default + isolated
    /// per-account profiles) share a bundle id, where `focusTargetBundleApp` would raise all of them.
    private func focusRunningApp(_ app: NSRunningApplication, expectedBundleId: String? = nil) {
        guard !app.isTerminated else { return }
        if let expected = expectedBundleId, !expected.isEmpty, app.bundleIdentifier != expected {
            return
        }
        if #available(macOS 14.0, *) {
            NSApp.yieldActivation(to: app)
            app.activate(options: [.activateAllWindows])
        } else {
            app.activate(options: [.activateAllWindows, .activateIgnoringOtherApps])
        }
        if mainWindow?.isVisible != true {
            NSApp.hide(nil)
        } else {
            mainWindow?.orderBack(nil)
        }
    }

    private func focusTargetProcess(_ pid: pid_t, expectedBundleId: String? = nil) {
        guard let app = NSRunningApplication(processIdentifier: pid) else { return }
        focusRunningApp(app, expectedBundleId: expectedBundleId)
    }

    private func schedulePostLaunchFocus(pid: pid_t, expectedBundleId: String? = nil) {
        cancelPendingFocusWorkItems()
        guard let app = NSRunningApplication(processIdentifier: pid), !app.isTerminated else { return }
        if let expected = expectedBundleId, !expected.isEmpty, app.bundleIdentifier != expected {
            return
        }
        for delay in [0.15, 0.42] {
            let item = DispatchWorkItem { [weak self] in
                self?.focusRunningApp(app, expectedBundleId: expectedBundleId)
            }
            pendingFocusWorkItems.append(item)
            DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: item)
        }
    }

    private func openSessionChatInNativeApp(userInfo: [AnyHashable: Any], completion: @escaping () -> Void) {
        let provider = (userInfo["provider"] as? String ?? "").lowercased()
        guard !provider.isEmpty else {
            completion()
            return
        }

        let bundleId: String = (userInfo["bundle_id"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? {
            switch provider {
            case "codex": return "com.openai.codex"
            case "claude": return "com.anthropic.claudefordesktop"
            case "antigravity": return "com.google.antigravity"
            default: return ""
            }
        }()

        var deepLinkStr = (userInfo["deep_link_url"] as? String).flatMap { $0.isEmpty ? nil : $0 }
        if deepLinkStr == nil && provider == "codex" {
            let rid = (userInfo["resume_id"] as? String) ?? (userInfo["session_id"] as? String) ?? ""
            if let uuid = Self.extractCodexUUID(rid) {
                deepLinkStr = "codex://threads/\(uuid)"
            }
        }

        // Always route Claude notifications through the backend so it inspects whether running
        // `Claude.app` instances are default or isolated `--user-data-dir` profiles and delivers
        // `claude://` only to the exact owning PID (never hijacking a lone isolated window).
        if provider == "claude" {
            fallbackOpenViaBackend(provider: provider, userInfo: userInfo, bundleId: bundleId, completion: completion)
            return
        }

        // Fast & authoritative path: open directly from the active GUI app (`nocap.app`) via NSWorkspace
        // so macOS Sonoma/Sequoia Cooperative Activation transfers window focus cleanly to the target chat!
        if !bundleId.isEmpty, let appURL = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundleId) {
            let wsConfig = NSWorkspace.OpenConfiguration()
            wsConfig.activates = true

            if let dl = deepLinkStr, let deepURL = URL(string: dl) {
                if dl.hasPrefix("claude://resume") {
                    // `claude://resume` requires Claude Desktop's main window on screen first
                    NSWorkspace.shared.openApplication(at: appURL, configuration: wsConfig) { [weak self] _, _ in
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.30) {
                            NSWorkspace.shared.open([deepURL], withApplicationAt: appURL, configuration: wsConfig) { _, _ in
                                DispatchQueue.main.async {
                                    self?.focusTargetBundleApp(bundleId)
                                    self?.schedulePostLaunchFocus(bundleId)
                                    completion()
                                }
                            }
                        }
                    }
                    return
                }

                NSWorkspace.shared.open([deepURL], withApplicationAt: appURL, configuration: wsConfig) { [weak self] _, err in
                    DispatchQueue.main.async {
                        if err == nil {
                            self?.focusTargetBundleApp(bundleId)
                            self?.schedulePostLaunchFocus(bundleId)
                            completion()
                        } else {
                            self?.fallbackOpenViaBackend(provider: provider, userInfo: userInfo, bundleId: bundleId, completion: completion)
                        }
                    }
                }
                return
            }

            if provider == "antigravity" {
                NSWorkspace.shared.openApplication(at: appURL, configuration: wsConfig) { [weak self] _, err in
                    DispatchQueue.main.async {
                        if err == nil {
                            self?.focusTargetBundleApp(bundleId)
                            self?.schedulePostLaunchFocus(bundleId)
                            completion()
                        } else {
                            self?.fallbackOpenViaBackend(provider: provider, userInfo: userInfo, bundleId: bundleId, completion: completion)
                        }
                    }
                }
                return
            }
        }

        // Fallback (e.g. older pre-existing Claude notification without precomputed deep_link_url)
        fallbackOpenViaBackend(provider: provider, userInfo: userInfo, bundleId: bundleId, completion: completion)
    }

    private func fallbackOpenViaBackend(
        provider: String,
        userInfo: [AnyHashable: Any],
        bundleId: String,
        completion: @escaping () -> Void
    ) {
        guard let url = URL(string: "http://127.0.0.1:4747/api/sessions/open") else {
            completion()
            return
        }
        var payload: [String: Any] = [
            "provider": provider,
            "auto_paste": false,
            "auto_send": false
        ]
        if let rid = userInfo["resume_id"] as? String, !rid.isEmpty {
            payload["resume_id"] = rid
        } else if let sid = userInfo["session_id"] as? String, !sid.isEmpty {
            payload["resume_id"] = sid
        }
        if let cwd = userInfo["cwd"] as? String, !cwd.isEmpty {
            payload["cwd"] = cwd
        }
        guard let body = try? JSONSerialization.data(withJSONObject: payload) else {
            completion()
            return
        }
        var req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10.0)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = body
        URLSession.shared.dataTask(with: req) { [weak self] data, response, _ in
            let httpOk = (response as? HTTPURLResponse).map { (200...299).contains($0.statusCode) } ?? false
            let json = httpOk
                ? data.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
                : nil
            let responseOk = (json?["ok"] as? Bool) ?? false
            // The backend reports the exact process it targeted when several windows share a bundle id.
            let targetPid: pid_t? = responseOk
                ? (json?["target_pid"] as? NSNumber)
                    .map(\.int64Value)
                    .flatMap { $0 > 0 ? pid_t(exactly: $0) : nil }
                : nil
            DispatchQueue.main.async {
                if let targetPid = targetPid {
                    let expected = bundleId.isEmpty ? nil : bundleId
                    self?.focusTargetProcess(targetPid, expectedBundleId: expected)
                    self?.schedulePostLaunchFocus(pid: targetPid, expectedBundleId: expected)
                } else if !bundleId.isEmpty && provider != "claude" {
                    self?.focusTargetBundleApp(bundleId)
                    self?.schedulePostLaunchFocus(bundleId)
                }
                completion()
            }
        }.resume()
    }

    private func openSessionsWithRetry(attempt: Int) {
        guard attempt < 12 else { return }
        let delay = attempt == 0 ? 0.25 : 0.35
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self = self, let wv = self.webView else { return }
            wv.evaluateJavaScript("typeof window.__nocapOpenView === 'function' ? (window.__nocapOpenView('sessions'), true) : false") { result, _ in
                if (result as? Bool) != true {
                    self.openSessionsWithRetry(attempt: attempt + 1)
                }
            }
        }
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        syncAccessibilityStatus()
        if Date() < suppressReopenUntil {
            pendingReopenWorkItem?.cancel()
            pendingReopenWorkItem = nil
            if let win = mainWindow, win.isVisible {
                win.orderBack(nil)
            }
        }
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
        if Date() < suppressReopenUntil {
            return false
        }
        // Debounce 140ms so if macOS sent kAEReopenApplication right before UNUserNotificationCenter
        // `didReceive` (which happens when clicking a notification banner while nocap has no open window),
        // `didReceive` cancels this work item and nocap's dashboard NEVER pops open!
        pendingReopenWorkItem?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self = self else { return }
            self.pendingReopenWorkItem = nil
            if Date() >= self.suppressReopenUntil {
                self.openDashboardWindow()
            }
        }
        pendingReopenWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.14, execute: work)
        return false
    }

    func applicationWillTerminate(_ notification: Notification) {
        notificationTimer?.invalidate()
        notificationTimer = nil
        store.stopPolling()
        webView?.configuration.userContentController.removeScriptMessageHandler(forName: "nocapSync")
        webView?.configuration.userContentController.removeScriptMessageHandler(forName: "nocapGoogleBilling")
        backendQueue.sync {
            if let proc = backendProcess, proc.isRunning {
                proc.terminate()
            }
            backendProcess = nil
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
        suppressReopenUntil = .distantPast
        pendingReopenWorkItem?.cancel()
        pendingReopenWorkItem = nil
        if let win = mainWindow {
            win.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            if webView?.url == nil, let url = URL(string: "http://127.0.0.1:4747") {
                webView?.load(URLRequest(url: url))
            }
            return
        }

        let config = WKWebViewConfiguration()
        let bridgeScript = WKUserScript(
            source: "window.__nocapNativeGoogleBilling = true;",
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        )
        config.userContentController.addUserScript(bridgeScript)
        config.userContentController.add(webDelegate, name: "nocapSync")
        config.userContentController.add(webDelegate, name: "nocapGoogleBilling")
        webDelegate.onSyncRequested = { [weak self] in
            self?.store.refresh(forceBackend: false)
            self?.drainPendingNotifications()
        }
        webDelegate.onGoogleBillingRequested = { [weak self] accountId, email, interactive in
            self?.startGoogleBillingSync(accountId: accountId, email: email, interactive: interactive)
        }
        webDelegate.onBackendBroken = { [weak self] done in
            guard let self = self else { done(); return }
            self.backendQueue.async {
                self.ensureBackendRunningLocked(forceRestart: true)
                done()
            }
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
        win.minSize = NSSize(width: 780, height: 540)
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

    private var bundleVersion: String? {
        Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String
    }

    private func terminateDuplicateInstances() {
        let myPid = ProcessInfo.processInfo.processIdentifier
        let bundleId = Bundle.main.bundleIdentifier ?? "local.nocap.app"
        let others = NSRunningApplication.runningApplications(withBundleIdentifier: bundleId)
            .filter { $0.processIdentifier != myPid }
        for app in others {
            app.terminate()
        }
        if !others.isEmpty {
            Thread.sleep(forTimeInterval: 0.25)
        }
    }

    private enum BackendHealth {
        case ready
        case stale
        case down
    }

    private func probeBackendHealth(timeout: TimeInterval = 0.6) -> BackendHealth {
        guard let healthURL = URL(string: "http://127.0.0.1:4747/api/health"),
              let rootURL = URL(string: "http://127.0.0.1:4747/") else {
            return .down
        }

        let lock = NSLock()
        let sem = DispatchSemaphore(value: 0)
        var healthStatus = 0
        var healthData: Data?
        var req = URLRequest(url: healthURL, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        req.timeoutInterval = timeout
        let healthTask = URLSession.shared.dataTask(with: req) { data, resp, _ in
            lock.lock()
            if let http = resp as? HTTPURLResponse {
                healthStatus = http.statusCode
            }
            healthData = data
            lock.unlock()
            sem.signal()
        }
        healthTask.resume()
        if sem.wait(timeout: .now() + timeout + 0.2) == .timedOut {
            healthTask.cancel()
        }

        lock.lock()
        let statusSnapshot = healthStatus
        let dataSnapshot = healthData
        lock.unlock()

        guard statusSnapshot == 200 else {
            return statusSnapshot == 0 ? .down : .stale
        }

        if let data = dataSnapshot,
           let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
            if let uiOk = obj["ui_ok"] as? Bool, !uiOk {
                return .stale
            }
            if let expected = bundleVersion,
               let running = obj["version"] as? String,
               !expected.isEmpty,
               running != expected {
                return .stale
            }
        }

        // Also verify GET / actually serves the UI HTML (not a 404 from an orphaned .app.bak cwd)
        let rootSem = DispatchSemaphore(value: 0)
        var rootOk = false
        var rootReq = URLRequest(url: rootURL, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        rootReq.timeoutInterval = timeout
        let rootTask = URLSession.shared.dataTask(with: rootReq) { data, resp, _ in
            lock.lock()
            if let http = resp as? HTTPURLResponse,
               http.statusCode == 200,
               let bytes = data,
               bytes.count > 50 {
                rootOk = true
            }
            lock.unlock()
            rootSem.signal()
        }
        rootTask.resume()
        if rootSem.wait(timeout: .now() + timeout + 0.2) == .timedOut {
            rootTask.cancel()
        }

        lock.lock()
        let rootOkSnapshot = rootOk
        lock.unlock()
        return rootOkSnapshot ? .ready : .stale
    }

    private func stopStaleBackendsLocked() {
        if let proc = backendProcess, proc.isRunning {
            proc.terminate()
        }
        backendProcess = nil

        let killer = Process()
        killer.executableURL = URL(fileURLWithPath: "/usr/bin/pkill")
        killer.arguments = ["-x", "nocap-server"]
        try? killer.run()
        killer.waitUntilExit()

        for _ in 0..<15 {
            if probeBackendHealth(timeout: 0.15) == .down {
                return
            }
            Thread.sleep(forTimeInterval: 0.1)
        }

        let forceKiller = Process()
        forceKiller.executableURL = URL(fileURLWithPath: "/usr/bin/pkill")
        forceKiller.arguments = ["-9", "-x", "nocap-server"]
        try? forceKiller.run()
        forceKiller.waitUntilExit()
        Thread.sleep(forTimeInterval: 0.2)
    }

    /// Must ONLY be called on `backendQueue` (serializes process spawn/stop cleanly).
    private func ensureBackendRunningLocked(forceRestart: Bool = false) {
        if !forceRestart {
            switch probeBackendHealth(timeout: 0.5) {
            case .ready:
                return
            case .stale:
                stopStaleBackendsLocked()
            case .down:
                break
            }
        } else {
            stopStaleBackendsLocked()
        }

        guard let resDir = Bundle.main.resourceURL else { return }
        let bin = resDir.appendingPathComponent("nocap-server")
        guard FileManager.default.isExecutableFile(atPath: bin.path) else { return }

        let proc = Process()
        proc.executableURL = bin
        proc.currentDirectoryURL = resDir
        proc.standardInput = FileHandle.nullDevice
        var env = ProcessInfo.processInfo.environment
        if AXIsProcessTrusted() {
            env["NOCAP_PARENT_AX"] = "1"
        }
        proc.environment = env
        proc.terminationHandler = { [weak self] finished in
            self?.backendQueue.async {
                if self?.backendProcess === finished {
                    self?.backendProcess = nil
                }
            }
        }
        try? proc.run()
        backendProcess = proc

        // Wait briefly for 127.0.0.1:4747 to bind and serve / (usually <50ms) so WKWebView never hits 404/refused
        for _ in 0..<30 {
            if probeBackendHealth(timeout: 0.2) == .ready {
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
