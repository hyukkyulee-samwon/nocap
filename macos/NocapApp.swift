import AppKit
import ApplicationServices
@preconcurrency import AVFoundation
import CryptoKit
@preconcurrency import Speech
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
    let keep_awake_for_banked_redeem: Bool?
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
    let session_5h_mode: String?
    let weekly_remaining: Double?
    let total_available_tokens: UInt64?
    let banked_count: Int
}

struct TRBillingInfo: Decodable {
    let plan_name: String?
    let renewal_day: Int?
    let next_renewal_date: String?
    let renewal_source: String?
}

struct TRAccount: Decodable, Identifiable {
    let id: String
    let provider: String
    let label: String
    let email: String?
    let plan: String?
    let session_5h_mode: String?
    let enabled: Bool
    let is_active_local: Bool?
    let has_credentials: Bool?
    let earliest_banked_expiry_hours: Double?
    let external_account_id: String?
    let billing: TRBillingInfo?
    let token_estimate: TRTokenEstimate
    let windows: [TRWindow]
    let banked_resets: [TRBanked]

    var aggregateWeeklyWindow: TRWindow? {
        windows.first { $0.id?.lowercased() == "seven_day" && $0.isAggregateWeeklyWindow }
            ?? windows.first(where: \.isAggregateWeeklyWindow)
    }

    var isWeeklyOnly: Bool {
        if let mode = session_5h_mode { return mode == "weekly_only" }
        if windows.contains(where: \.isProvider5hWindow) { return false }
        switch provider {
        case "claude":
            return [plan, billing?.plan_name, token_estimate.tier_label].contains {
                $0?.lowercased().contains("ultra") == true
            }
        case "codex":
            return aggregateWeeklyWindow != nil
        default:
            return false
        }
    }

    var sessionWindow: TRWindow? {
        guard !isWeeklyOnly else { return nil }
        return windows.first(where: \.isProvider5hWindow) ?? windows.first(where: \.isPrimary5hWindow)
    }
}

struct TRTokenEstimate: Decodable {
    let tier_label: String
    let weekly_capacity_tokens: UInt64
    let remaining_weekly_tokens: UInt64?
    let total_available_tokens: UInt64?
}

struct TRWindow: Decodable {
    let id: String?
    let label: String
    let remaining_percent: Double?
    let window_seconds: UInt64?
    let resets_at: String?

    var isScopedSecondaryWindow: Bool {
        let key = id?.lowercased() ?? ""
        let name = label.lowercased()
        let scopes = ["spark", "fable", "overage_included", "sonnet", "opus", "oauth apps", "oauth_apps", "cowork"]
        return key.hasPrefix("claude-limit-") || scopes.contains { key.contains($0) || name.contains($0) }
    }

    var isPrimary5hWindow: Bool {
        guard !isScopedSecondaryWindow else { return false }
        let name = label.lowercased()
        return id?.lowercased() == "five_hour" || (window_seconds.map { $0 <= 21_600 } ?? false)
            || name.contains("5h") || name.contains("session")
    }

    var isProvider5hWindow: Bool {
        isPrimary5hWindow && id != "manual-session"
    }

    var hasWeeklyCadence: Bool {
        let name = label.lowercased()
        return id?.lowercased() == "seven_day" || (window_seconds.map { $0 >= 86_400 } ?? false)
            || name.contains("weekly") || name.contains("7d")
    }

    var isAggregateWeeklyWindow: Bool {
        !isScopedSecondaryWindow && !isPrimary5hWindow && hasWeeklyCadence
    }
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
    guard let win = acc.sessionWindow,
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
    guard let win = acc.aggregateWeeklyWindow,
          let dt = parseISO8601Date(win.resets_at) else {
        return nil
    }
    let hrs = dt.timeIntervalSinceNow / 3600.0
    guard hrs > 0 else { return nil }
    return formatShortDurationHours(hrs)
}

func primaryWindowPercent(_ acc: TRAccount) -> Double? {
    if let weekly = acc.aggregateWeeklyWindow { return weekly.remaining_percent }
    guard !acc.isWeeklyOnly else { return nil }
    let primary = acc.sessionWindow ?? acc.windows.first { !$0.isScopedSecondaryWindow }
    return primary?.remaining_percent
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
        // Banked expiries and usable weekly quotas come first, followed by weekly
        // recovery, primary sessions, and finally explicitly labeled scoped weeklies.
        enum Priority: Int { case usableWeekly, weeklyRecovery, session, scopedWeekly }
        var candidates: [(priority: Priority, hours: Double, tag: String)] = []

        for acc in dash.accounts where acc.enabled {
            let tag = providerShortCode(acc.provider)
            let weeklyOnly = acc.isWeeklyOnly
            for win in acc.windows {
                guard let resetDate = parseISO8601Date(win.resets_at) else { continue }
                let hours = resetDate.timeIntervalSince(now) / 3600
                guard hours > 0 else { continue }
                if win.isAggregateWeeklyWindow {
                    let priority: Priority = (win.remaining_percent ?? 100) > 5 ? .usableWeekly : .weeklyRecovery
                    candidates.append((priority, hours, tag))
                } else if !weeklyOnly && win.isPrimary5hWindow {
                    candidates.append((.session, hours, tag))
                } else if win.isScopedSecondaryWindow && win.hasWeeklyCadence {
                    candidates.append((.scopedWeekly, hours, "\(tag) scoped · \(win.label)"))
                }
            }
            if let bankedH = acc.earliest_banked_expiry_hours, bankedH > 0 {
                candidates.append((.usableWeekly, bankedH, tag))
            }
        }

        if let best = candidates.min(by: { ($0.priority.rawValue, $0.hours) < ($1.priority.rawValue, $1.hours) }) {
            let h = best.hours
            let tag = best.tag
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

/// Local server origin shared by the web view, the health probe, and every API call.
enum NocapEndpoint {
    static let base = URL(string: "http://127.0.0.1:4747")!

    static func api(_ path: String) -> URL {
        URL(string: "http://127.0.0.1:4747/api/\(path)") ?? base
    }
}

private struct NocapHealth: Decodable {
    let app: String
    let ok: Bool
    let pid: Int32
    let version: String?
    let ui_ok: Bool?

    static func verified(_ data: Data) -> Self? {
        guard let status = try? JSONDecoder().decode(Self.self, from: data),
              status.app == "nocap", status.ok, status.pid > 0 else { return nil }
        return status
    }
}

private func nativeDisplayText(_ text: String, maskEmails: Bool = UserDefaults.standard.object(forKey: "nocap-privacy") as? Bool ?? true) -> String {
    guard maskEmails else { return text }
    return text.replacingOccurrences(
        of: #"([\w.!#$%&'*+/=?^_`{|}~-])[\w.!#$%&'*+/=?^_`{|}~-]*@([\w-]+(?:\.[\w-]+)*)"#,
        with: "$1***@$2", options: .regularExpression
    )
}

private struct PollSequence {
    private(set) var current: UInt64 = 0
    mutating func next() -> UInt64 {
        current += 1
        return current
    }
}

struct TRRemoteDevice: Decodable {
    let device_id: String
    let last_seen_at: String?
    let connected: Bool?
}

/// Mirrors `chat_protocol::RemoteStatus`. Everything beyond the two flags is optional so a
/// server that is older or newer than this wrapper never breaks decoding.
struct TRRemoteStatus: Decodable {
    let enabled: Bool
    let listening: Bool
    let port: Int?
    let bind_address: String?
    let tailscale_ip: String?
    let tailscale_dns: String?
    let tunnel_mode: String?
    let tunnel_url: String?
    let cloudflared_installed: Bool?
    let devices: [TRRemoteDevice]?
    let last_error: String?
}

/// The slice of `chat_protocol::HarnessThreadSummary` the wrapper needs to know whether a turn is live.
struct TRThreadActivity: Decodable {
    let thread_id: String
    let status: String?
    let active_turn_id: String?
    let pending_approval_count: Int?

    var isActive: Bool {
        if let turn = active_turn_id, !turn.isEmpty { return true }
        return status == "running" || status == "stopping" || status == "needs_approval"
    }
}

/// "Tailscale" / "Cloudflare" / "Direct" for an enabled gateway.
func remoteModeLabel(_ status: TRRemoteStatus) -> String {
    switch status.tunnel_mode ?? "none" {
    case "cloudflare":
        return "Cloudflare"
    case "tailscale_serve":
        return "Tailscale"
    default:
        if let ip = status.tailscale_ip, !ip.isEmpty, status.bind_address == ip {
            return "Tailscale"
        }
        return "Direct"
    }
}

/// One-line popover summary: "Off", "Tailscale · 2 devices · 1 active", "Cloudflare · starting…".
func remoteStatusSummary(_ status: TRRemoteStatus?, now: Date = Date()) -> String {
    guard let status = status else { return "Checking…" }
    guard status.enabled else { return "Off" }
    let mode = remoteModeLabel(status)
    guard status.listening else { return "\(mode) · starting…" }
    let devices = status.devices ?? []
    var parts = [mode, devices.count == 1 ? "1 device" : "\(devices.count) devices"]
    let active = devices.filter { device in
        if let connected = device.connected {
            return connected
        }
        guard let seen = parseISO8601Date(device.last_seen_at) else { return false }
        return now.timeIntervalSince(seen) < 120
    }.count
    if active > 0 {
        parts.append("\(active) active")
    }
    return parts.joined(separator: " · ")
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
    @Published var remote: TRRemoteStatus?
    @Published var remoteBusy = false
    @Published var remoteError: String?
    @Published var pendingApprovalCount = 0
    @Published var pendingApprovalThreadID: String?
    var onStatusChange: ((String) -> Void)?
    var onConnectionLost: (() -> Void)?
    /// Fired after every remote/turn poll with "should the Mac stay awake right now?".
    var onKeepAwakeChange: ((Bool) -> Void)?
    /// Fired when the quick toggle cannot pick a tunnel on its own and the pairing sheet must decide.
    var onRemoteNeedsPairing: (() -> Void)?

    private var timer: Timer?
    private var latestRequestID: UInt64 = 0
    private var inFlightRegularRefresh = false
    private var inFlightForceRefresh = false
    private var pendingRegularRefresh = false
    private var hasActiveTurn = false
    private var keepAwakeForBankedRedeem = false
    private var remotePollSeq = PollSequence()
    private var activityPollSeq = PollSequence()
    private var remoteStatusFailures = 0
    private var activityFailures = 0
    private var dashboardKeepAwakeFailures = 0
    /// A poll that fails this many times in a row stops counting as "still enabled / still running".
    private let keepAwakeFailureLimit = 4

    func startPolling() {
        timer?.invalidate()
        refresh(forceBackend: false)
        fetchSetupStatus()
        fetchUpdateStatus()
        refreshKeepAwakeSignals()
        timer = Timer.scheduledTimer(withTimeInterval: 30, repeats: true) { [weak self] _ in
            self?.refresh(forceBackend: false)
            self?.refreshKeepAwakeSignals()
        }
    }

    func stopPolling() {
        timer?.invalidate()
        timer = nil
    }

    /// Remote gateway state, live-turn state, and imminent banked-reset auto-redeem keep-awake signal.
    func refreshKeepAwakeSignals() {
        fetchRemoteStatus()
        fetchThreadActivity()
    }

    private func publishKeepAwake() {
        onKeepAwakeChange?((remote?.enabled ?? false) || hasActiveTurn || keepAwakeForBankedRedeem)
    }

    func fetchRemoteStatus() {
        let requestID = remotePollSeq.next()
        var req = URLRequest(url: NocapEndpoint.api("remote/status"), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 8)
        req.timeoutInterval = 8
        URLSession.shared.dataTask(with: req) { [weak self] data, resp, _ in
            let decoded: TRRemoteStatus? = {
                guard let http = resp as? HTTPURLResponse, http.statusCode == 200, let data = data else { return nil }
                return try? JSONDecoder().decode(TRRemoteStatus.self, from: data)
            }()
            DispatchQueue.main.async {
                guard let self = self, requestID == self.remotePollSeq.current else { return }
                if let decoded = decoded {
                    self.remoteStatusFailures = 0
                    self.remote = decoded
                    if decoded.enabled && decoded.listening {
                        self.remoteError = nil
                    }
                } else {
                    // One missed poll (server restarting, Mac just woke) must not drop the assertion.
                    self.remoteStatusFailures += 1
                    if self.remoteStatusFailures >= self.keepAwakeFailureLimit {
                        self.remote = nil
                    }
                }
                self.publishKeepAwake()
            }
        }.resume()
    }

    func fetchThreadActivity() {
        let requestID = activityPollSeq.next()
        var req = URLRequest(url: NocapEndpoint.api("harness/threads"), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 8)
        req.timeoutInterval = 8
        URLSession.shared.dataTask(with: req) { [weak self] data, resp, _ in
            let decoded: [TRThreadActivity]? = {
                guard let http = resp as? HTTPURLResponse, http.statusCode == 200, let data = data else { return nil }
                return try? JSONDecoder().decode([TRThreadActivity].self, from: data)
            }()
            DispatchQueue.main.async {
                guard let self = self, requestID == self.activityPollSeq.current else { return }
                if let threads = decoded {
                    self.activityFailures = 0
                    self.hasActiveTurn = threads.contains { $0.isActive }
                    let waiting = threads.filter { ($0.pending_approval_count ?? 0) > 0 }
                    self.pendingApprovalCount = waiting.reduce(0) { $0 + ($1.pending_approval_count ?? 0) }
                    self.pendingApprovalThreadID = waiting.first?.thread_id
                } else {
                    self.activityFailures += 1
                    if self.activityFailures >= self.keepAwakeFailureLimit {
                        self.hasActiveTurn = false
                        self.pendingApprovalCount = 0
                        self.pendingApprovalThreadID = nil
                    }
                }
                self.publishKeepAwake()
            }
        }.resume()
    }

    /// Quick toggle from the menu bar popover. Turning on reuses the stable Tailscale HTTPS name when
    /// MagicDNS exists, then a Cloudflare tunnel; with neither available the pairing sheet has to choose.
    func setRemoteEnabled(_ enabled: Bool) {
        guard !remoteBusy else { return }
        var req: URLRequest
        if enabled {
            let tunnel: String
            if let dns = remote?.tailscale_dns, !dns.isEmpty {
                tunnel = "tailscale_serve"
            } else if remote?.cloudflared_installed == true {
                tunnel = "cloudflare"
            } else {
                onRemoteNeedsPairing?()
                return
            }
            var body: [String: Any] = ["bind_addr": "127.0.0.1", "tunnel": tunnel]
            if let port = remote?.port, port > 0 {
                body["port"] = port
            }
            req = URLRequest(url: NocapEndpoint.api("remote/enable"))
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
            req.httpBody = try? JSONSerialization.data(withJSONObject: body)
        } else {
            req = URLRequest(url: NocapEndpoint.api("remote/disable"))
        }
        req.httpMethod = "POST"
        // Bringing a tunnel up can take a while; never leave the switch spinning forever.
        req.timeoutInterval = 60
        remoteBusy = true
        remoteError = nil
        URLSession.shared.dataTask(with: req) { [weak self] data, resp, err in
            let ok = (resp as? HTTPURLResponse).map { (200...299).contains($0.statusCode) } ?? false
            let decoded = ok ? data.flatMap { try? JSONDecoder().decode(TRRemoteStatus.self, from: $0) } : nil
            let failure: String? = {
                if ok { return nil }
                if let data = data,
                   let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                   let message = obj["error"] as? String, !message.isEmpty {
                    return message
                }
                return err?.localizedDescription ?? "Remote access could not be changed"
            }()
            DispatchQueue.main.async {
                guard let self = self else { return }
                self.remoteBusy = false
                self.remoteError = failure
                if let decoded = decoded {
                    self.remoteStatusFailures = 0
                    self.remote = decoded
                    self.publishKeepAwake()
                }
                self.fetchRemoteStatus()
            }
        }.resume()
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
                            self.dashboardKeepAwakeFailures = 0
                            self.keepAwakeForBankedRedeem = decoded.keep_awake_for_banked_redeem ?? false
                            self.publishKeepAwake()
                            self.onStatusChange?(formatMenuBarTitle(decoded))
                        case .failure(let error):
                            self.dashboardKeepAwakeFailures += 1
                            if self.dashboardKeepAwakeFailures >= self.keepAwakeFailureLimit {
                                self.keepAwakeForBankedRedeem = false
                                self.publishKeepAwake()
                            }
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
    let onOpenPairing: () -> Void
    let onOpenThread: (String) -> Void
    let onQuit: () -> Void

    private var remoteIsOn: Bool { store.remote?.enabled ?? false }

    private var remoteDotColor: Color {
        guard let remote = store.remote, remote.enabled else { return Color.primary.opacity(0.25) }
        return remote.listening
            ? Color(red: 0.09, green: 0.64, blue: 0.29)
            : Color(red: 0.85, green: 0.47, blue: 0.02)
    }

    /// Remote mobile gateway: live state, on/off switch, and a shortcut to the pairing QR.
    private var remoteRow: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 8) {
                Image(systemName: "iphone")
                    .font(.system(size: 11))
                    .foregroundColor(.secondary)
                VStack(alignment: .leading, spacing: 1) {
                    Text("Mobile Remote")
                        .font(.system(size: 11))
                        .foregroundColor(.secondary)
                    HStack(spacing: 4) {
                        Circle()
                            .fill(remoteDotColor)
                            .frame(width: 5, height: 5)
                        Text(store.remoteBusy ? "Working…" : remoteStatusSummary(store.remote))
                            .font(.system(size: 9.5, weight: .medium, design: .monospaced))
                            .foregroundColor(.secondary)
                            .lineLimit(1)
                    }
                }
                Spacer()
                Button("Pair…", action: onOpenPairing)
                    .font(.system(size: 9.5, weight: .semibold))
                    .buttonStyle(.bordered)
                    .controlSize(.mini)
                    .help("Open mobile pairing (QR) in the dashboard")
                Toggle("", isOn: Binding(
                    get: { remoteIsOn },
                    set: { store.setRemoteEnabled($0) }
                ))
                .labelsHidden()
                .toggleStyle(.switch)
                .controlSize(.mini)
                .disabled(store.remoteBusy || store.remote == nil)
                .help(remoteIsOn ? "Turn off remote mobile access" : "Turn on remote mobile access")
            }
            if let problem = store.remoteError ?? (remoteIsOn ? store.remote?.last_error : nil), !problem.isEmpty {
                Text(problem)
                    .font(.system(size: 9.5))
                    .foregroundColor(Color(red: 0.86, green: 0.15, blue: 0.15))
                    .lineLimit(2)
            } else if remoteIsOn {
                Text("Mac stays awake while remote is on (a closed lid on battery still sleeps).")
                    .font(.system(size: 9.5))
                    .foregroundColor(.secondary)
                    .lineLimit(2)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 6)
    }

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
                            Text(nativeDisplayText(top.label))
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
                                            Text(nativeDisplayText(acc.label))
                                                .font(.system(size: 12, weight: .medium))
                                                .lineLimit(1)
                                            if acc.provider == "claude" && acc.isWeeklyOnly {
                                                Text("No 5h")
                                                    .font(.system(size: 9, weight: .medium))
                                                    .foregroundColor(.secondary)
                                                    .padding(.horizontal, 4)
                                                    .background(Color.secondary.opacity(0.12), in: Capsule())
                                                    .fixedSize()
                                                    .help("No 5h limit · Weekly cap only")
                                            }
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

            if store.pendingApprovalCount > 0, let threadID = store.pendingApprovalThreadID {
                HStack(spacing: 8) {
                    Image(systemName: "lock.shield.fill")
                        .font(.system(size: 11))
                        .foregroundColor(.orange)
                    Text(store.pendingApprovalCount == 1
                         ? "1 approval waiting"
                         : "\(store.pendingApprovalCount) approvals waiting")
                        .font(.system(size: 11, weight: .semibold))
                    Spacer()
                    Button("Review") { onOpenThread(threadID) }
                        .font(.system(size: 10, weight: .semibold))
                        .buttonStyle(.borderedProminent)
                        .controlSize(.mini)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 7)
                .background(Color.orange.opacity(0.12))

                Divider()
            }

            remoteRow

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

class BillingSyncController: NSObject, WKNavigationDelegate, WKUIDelegate, NSWindowDelegate {
    let accountId: String
    let email: String?
    let interactive: Bool
    var onFinished: (([String: Any]?) -> Void)?

    private var window: NSWindow?
    fileprivate var statusLabel: NSTextField?
    fileprivate var webView: WKWebView?
    private var pollTimer: Timer?
    private var timeoutWorkItem: DispatchWorkItem?
    fileprivate var isCompleted = false
    fileprivate var inFlightParse = false
    fileprivate var notFoundChecks = 0
    fileprivate var parseTask: URLSessionDataTask?

    init(accountId: String, email: String?, interactive: Bool) {
        self.accountId = accountId
        self.email = email?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.interactive = interactive
        super.init()
    }

    private static func dataStoreUUID(for storeKey: String) -> UUID {
        let digest = Array(SHA256.hash(data: Data(storeKey.utf8)))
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

    fileprivate var accountKey: String {
        email.flatMap { $0.isEmpty ? nil : $0 } ?? accountId
    }

    fileprivate func start(
        provider: String,
        storeKey: String,
        initialURLString: String,
        banner: String,
        windowTitle: String? = nil
    ) {
        let config = WKWebViewConfiguration()
        config.preferences.javaScriptCanOpenWindowsAutomatically = true
        if #available(macOS 14.0, *) {
            config.websiteDataStore = WKWebsiteDataStore(forIdentifier: Self.dataStoreUUID(for: storeKey))
        } else if provider == "Claude" {
            config.websiteDataStore = .nonPersistent()
        }

        let wv = WKWebView(frame: NSRect(x: 0, y: 0, width: 540, height: 640), configuration: config)
        wv.customUserAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15"
        wv.navigationDelegate = self
        wv.uiDelegate = self
        self.webView = wv

        if interactive {
            let container = NSView(frame: NSRect(x: 0, y: 0, width: 540, height: 684))
            let bannerView = NSView(frame: NSRect(x: 0, y: 640, width: 540, height: 44))
            bannerView.wantsLayer = true
            bannerView.layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor
            bannerView.autoresizingMask = [.width, .minYMargin]

            let label = NSTextField(labelWithString: banner)
            label.font = NSFont.systemFont(ofSize: 12, weight: .medium)
            label.textColor = NSColor.labelColor
            label.lineBreakMode = .byTruncatingTail
            label.frame = NSRect(x: 14, y: 12, width: 512, height: 20)
            label.autoresizingMask = [.width]
            bannerView.addSubview(label)
            self.statusLabel = label

            wv.frame = NSRect(x: 0, y: 0, width: 540, height: 640)
            wv.autoresizingMask = [.width, .height]
            container.addSubview(wv)
            container.addSubview(bannerView)

            let win = NSWindow(
                contentRect: NSRect(x: 0, y: 0, width: 540, height: 684),
                styleMask: [.titled, .closable, .resizable],
                backing: .buffered,
                defer: false
            )
            win.minSize = NSSize(width: 440, height: 520)
            let emailSuffix = (email?.isEmpty == false) ? " — \(email!)" : ""
            win.title = windowTitle ?? "\(provider) 구독 결제일 자동 인식\(emailSuffix)"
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

        if let url = URL(string: initialURLString) {
            wv.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20))
        }

        pollTimer = Timer.scheduledTimer(withTimeInterval: 1.3, repeats: true) { [weak self] _ in
            self?.inspectCurrentPageIfReady()
        }
    }

    fileprivate func inspectCurrentPageIfReady() {}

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

    fileprivate func finish(result: [String: Any]?) {
        guard !isCompleted else { return }
        isCompleted = true
        pollTimer?.invalidate()
        pollTimer = nil
        timeoutWorkItem?.cancel()
        timeoutWorkItem = nil
        parseTask?.cancel()
        parseTask = nil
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
        if !interactive && shouldAbortSilentNavigation(to: url) {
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

    fileprivate func shouldAbortSilentNavigation(to url: URL) -> Bool { false }
}

final class GoogleBillingSyncController: BillingSyncController {
    private var triedGoogleOneFallback = false

    func start() {
        let targetPlay = "https://play.google.com/store/account/subscriptions?hl=en"
        let initialURLString: String
        if interactive, let em = email, !em.isEmpty,
           let encEmail = em.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed),
           let encCont = targetPlay.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) {
            initialURLString = "https://accounts.google.com/AccountChooser?Email=\(encEmail)&continue=\(encCont)"
        } else {
            initialURLString = targetPlay
        }
        start(provider: "Google", storeKey: "nocap-google-billing:\(accountKey.lowercased())",
              initialURLString: initialURLString, banner: bannerInitialText())
    }

    override fileprivate func shouldAbortSilentNavigation(to url: URL) -> Bool {
        url.host?.lowercased().contains("accounts.google.com") == true
    }

    private func bannerInitialText() -> String {
        if let em = email, !em.isEmpty {
            return "🔐 \(em) 계정으로 로그인하면 결제일을 자동으로 읽어 창이 닫힙니다"
        }
        return "🔐 Google 계정으로 로그인하면 결제일을 자동으로 읽어 창이 닫힙니다"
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

    override fileprivate func inspectCurrentPageIfReady() {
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

final class ClaudeBillingSyncController: BillingSyncController {
    private static let billingURL = "https://claude.ai/settings/billing"
    var expectedOrgUuid: String?
    private var matchedResult: [String: Any]?

    private var initialBanner: String {
        if let email, !email.isEmpty {
            return "🔐 \(email) 계정으로 claude.ai에 로그인하면 결제일을 자동으로 읽어 창이 닫힙니다"
        }
        return "🔐 claude.ai에 로그인하면 결제일을 자동으로 읽어 창이 닫힙니다"
    }

    func start() {
        start(provider: "Claude", storeKey: "nocap-claude-billing:\(accountKey.lowercased())",
              initialURLString: Self.billingURL, banner: initialBanner)
    }

    override fileprivate func finish(result: [String: Any]?) {
        super.finish(result: matchedResult ?? result)
    }

    override fileprivate func shouldAbortSilentNavigation(to url: URL) -> Bool {
        let host = url.host?.lowercased() ?? ""
        let path = url.path.lowercased()
        return host == "accounts.google.com" || host == "challenges.cloudflare.com" || host == "auth.claude.ai"
            || path.hasPrefix("/login") || path.hasPrefix("/signin") || path.hasPrefix("/oauth") || path.hasPrefix("/auth")
    }

    func webView(_ webView: WKWebView, didReceiveServerRedirectForProvisionalNavigation navigation: WKNavigation!) {
        if !interactive, let url = webView.url, shouldAbortSilentNavigation(to: url) {
            finish(result: nil)
        }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard matchedResult == nil else { return }
        notFoundChecks = 0
        if webView.url?.path == "/settings/billing" {
            statusLabel?.stringValue = "🔎 Claude 결제 설정에서 재결제일을 읽는 중..."
        } else {
            statusLabel?.stringValue = initialBanner
        }
        inspectCurrentPageIfReady()
    }

    override fileprivate func inspectCurrentPageIfReady() {
        guard !isCompleted, !inFlightParse, let wv = webView, let url = wv.url else { return }
        if shouldAbortSilentNavigation(to: url) {
            if !interactive { finish(result: nil) }
            return
        }
        let host = url.host?.lowercased() ?? ""
        guard url.scheme == "https", host == "claude.ai" || host.hasSuffix(".claude.ai"),
              notFoundChecks < 5 || url.path != "/settings/billing" else { return }

        let script = #"""
        const { protocol, hostname, pathname } = location;
        if (protocol !== 'https:' || !(hostname === 'claude.ai' || hostname.endsWith('.claude.ai'))
            || /^\/(login|oauth|auth)/i.test(pathname)) return null;
        const ready = document.readyState;
        const loginControls = document.querySelectorAll('input[name="email"], button');
        const isLoginPage = Array.from(loginControls).some(el => el.getClientRects().length &&
          (el.matches('input, form[action*="/login"] button') || /^(log in|sign in|continue with google)$/i.test(el.innerText.trim())));
        if (isLoginPage || !/^\/settings\/billing\/?$/.test(pathname)) return { ready, isLoginPage };

        // Bound each request so a stalled API still leaves time for the DOM fallback.
        async function fetchJSON(path) {
          const controller = new AbortController();
          const timeout = setTimeout(() => controller.abort(), 2200);
          try {
            const response = await fetch(path, {
              credentials: 'include', mode: 'same-origin', redirect: 'error', signal: controller.signal
            });
            return response.ok ? await response.json() : null;
          } catch {
            return null;
          } finally {
            clearTimeout(timeout);
          }
        }
        const [account, organizations] = await Promise.all([fetchJSON('/api/account'), fetchJSON('/api/organizations')]);
        let detectedEmail = account?.email_address || account?.email;
        if (!detectedEmail) {
          const bootstrap = await fetchJSON('/api/bootstrap');
          detectedEmail = bootstrap?.account?.email_address || bootstrap?.account?.email;
        }
        const orgs = Array.isArray(organizations) ? organizations.filter(org => typeof org?.uuid === 'string' && org.uuid) : [];
        const org = orgs.find(org => org.uuid.toLowerCase() === expectedOrgUuid.toLowerCase())
          || orgs.find(org => Array.isArray(org.capabilities) && org.capabilities.includes('chat'))
          || orgs[0];
        let subscriptionJson = null;
        if (org) {
          const prefix = '/api/organizations/' + encodeURIComponent(org.uuid);
          for (const suffix of ['/subscription_details', '/billing']) {
            const data = await fetchJSON(prefix + suffix);
            if (data && typeof data === 'object' && Object.keys(data).length) {
              subscriptionJson = data;
              break;
            }
          }
          subscriptionJson ??= org;
        }
        const bodyText = document.body ? (document.body.innerText || '').slice(0, 12000) : '';
        detectedEmail ||= bodyText.match(/[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}/i)?.[0];
        return { ready, isLoginPage, detectedEmail: detectedEmail || '', detectedOrgUuid: org?.uuid || '',
                 subscriptionJson, bodyText };
        """#
        inFlightParse = true
        wv.callAsyncJavaScript(script, arguments: ["expectedOrgUuid": expectedOrgUuid ?? ""],
                               in: nil, in: .defaultClient) { [weak self] result in
            guard let self, !self.isCompleted else { return }
            self.inFlightParse = false
            guard wv.url == url, case .success(let value) = result, let page = value as? [String: Any] else { return }
            if page["isLoginPage"] as? Bool == true {
                self.statusLabel?.stringValue = self.initialBanner
                if !self.interactive { self.finish(result: nil) }
                return
            }
            guard let bodyText = page["bodyText"] as? String else {
                // Login may land at the chat home instead of returning to settings.
                if page["ready"] as? String == "complete", ["/", "", "/new"].contains(url.path), !wv.isLoading {
                    wv.load(URLRequest(url: URL(string: Self.billingURL)!))
                }
                return
            }
            var payload: [String: Any] = [
                "detected_email": page["detectedEmail"] as? String ?? "",
                "detected_org_uuid": page["detectedOrgUuid"] as? String ?? "",
                "body_text": bodyText,
                "force_override_manual": self.interactive
            ]
            if let subscription = page["subscriptionJson"], !(subscription is NSNull) {
                payload["subscription_json"] = subscription
            }
            self.submit(payload, complete: page["ready"] as? String == "complete")
        }
    }

    private func submit(_ payload: [String: Any], complete: Bool) {
        guard let encodedId = accountId.addingPercentEncoding(withAllowedCharacters: .alphanumerics),
              let url = URL(string: "http://127.0.0.1:4747/api/accounts/\(encodedId)/claude-billing-parse"),
              let body = try? JSONSerialization.data(withJSONObject: payload) else { return }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 4)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = body
        inFlightParse = true
        parseTask = URLSession.shared.dataTask(with: request) { [weak self] data, response, _ in
            DispatchQueue.main.async {
                guard let self, !self.isCompleted else { return }
                self.parseTask = nil
                self.inFlightParse = false
                guard let http = response as? HTTPURLResponse, http.statusCode == 200, let data,
                      let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return }
                self.handleParseResult(obj, complete: complete, payload: payload)
            }
        }
        parseTask?.resume()
    }

    private func handleParseResult(_ obj: [String: Any], complete: Bool, payload: [String: Any]) {
        switch obj["status"] as? String {
        case "matched":
            matchedResult = obj
            guard interactive else { finish(result: obj); return }
            inFlightParse = true
            let iso = obj["next_renewal_date"] as? String ?? ""
            statusLabel?.stringValue = "✅ Claude 결제일 자동 연동 완료! (\(iso))"
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in self?.finish(result: obj) }
        case "email_mismatch", "account_mismatch":
            guard interactive else { finish(result: obj); return }
            notFoundChecks = 0
            expectedOrgUuid = obj["expected_org_uuid"] as? String ?? expectedOrgUuid
            let expected = obj["expected_email"] as? String ?? email ?? expectedOrgUuid ?? accountId
            let detected = [obj["detected_email"], obj["detected_org_uuid"], payload["detected_email"], payload["detected_org_uuid"]]
                .compactMap { $0 as? String }.first { !$0.isEmpty } ?? "?"
            statusLabel?.stringValue = "⚠️ 다른 Claude 계정(\(detected))으로 로그인되어 있습니다 — \(expected) 계정으로 전환해 주세요"
        case "not_found" where complete:
            notFoundChecks += 1
            if notFoundChecks >= 5 {
                guard interactive else { finish(result: obj); return }
                statusLabel?.stringValue = "ℹ️ Claude 결제 설정에서 재결제일을 찾지 못했습니다. 구독 정보를 확인해 주세요"
            }
        default:
            break
        }
    }
}

final class ApiCreditBalanceSyncController: BillingSyncController {
    let provider: String
    private var matchedResult: [String: Any]?
    private var redirectedToTarget = false

    init(accountId: String, provider: String, email: String?, interactive: Bool) {
        self.provider = provider
        super.init(accountId: accountId, email: email, interactive: interactive)
    }

    private var targetURLString: String {
        switch provider {
        case "codex":
            return "https://platform.openai.com/settings/organization/billing/credit-grants"
        case "claude":
            return "https://platform.claude.com/spending/billing"
        default:
            if interactive, let em = email, !em.isEmpty,
               let enc = em.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) {
                return "https://console.cloud.google.com/billing?authuser=\(enc)"
            }
            return "https://console.cloud.google.com/billing"
        }
    }

    private var providerDisplayName: String {
        switch provider {
        case "codex": return "OpenAI Platform"
        case "claude": return "Claude Console"
        default: return "Google Cloud Billing"
        }
    }

    private var initialBanner: String {
        if let email, !email.isEmpty {
            return "🔐 \(email) 계정으로 \(providerDisplayName)에 로그인하면 실제 크레딧 잔액을 자동으로 읽어 창이 닫힙니다"
        }
        return "🔐 \(providerDisplayName)에 로그인하면 실제 크레딧 잔액을 자동으로 읽어 창이 닫힙니다"
    }

    func start() {
        let emailSuffix = (email?.isEmpty == false) ? " — \(email!)" : ""
        start(
            provider: providerDisplayName,
            storeKey: "nocap-api-credits-\(provider):\(accountKey.lowercased())",
            initialURLString: targetURLString,
            banner: initialBanner,
            windowTitle: "\(providerDisplayName) API 크레딧 잔액 자동 동기화\(emailSuffix)"
        )
    }

    override fileprivate func finish(result: [String: Any]?) {
        super.finish(result: matchedResult ?? result)
    }

    override fileprivate func shouldAbortSilentNavigation(to url: URL) -> Bool {
        let host = url.host?.lowercased() ?? ""
        let path = url.path.lowercased()
        return host == "auth.openai.com"
            || host == "auth0.openai.com"
            || host == "accounts.google.com"
            || host == "auth.claude.ai"
            || host == "challenges.cloudflare.com"
            || path.hasPrefix("/login")
            || path.hasPrefix("/signin")
            || path.hasPrefix("/u/login")
            || path.hasPrefix("/oauth")
    }

    private func isTargetHost(_ host: String) -> Bool {
        switch provider {
        case "codex":
            return host == "platform.openai.com" || host.hasSuffix(".openai.com")
        case "claude":
            return host == "platform.claude.com" || host == "console.anthropic.com" || host.hasSuffix(".claude.com")
        default:
            return host == "console.cloud.google.com"
        }
    }

    func webView(_ webView: WKWebView, didReceiveServerRedirectForProvisionalNavigation navigation: WKNavigation!) {
        if !interactive, let url = webView.url, shouldAbortSilentNavigation(to: url) {
            finish(result: nil)
        }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard matchedResult == nil else { return }
        notFoundChecks = 0
        if let url = webView.url, isTargetHost(url.host?.lowercased() ?? "") {
            statusLabel?.stringValue = "🔎 \(providerDisplayName)에서 실제 API 크레딧 잔액을 읽는 중..."
        } else {
            statusLabel?.stringValue = initialBanner
        }
        inspectCurrentPageIfReady()
    }

    override fileprivate func inspectCurrentPageIfReady() {
        guard !isCompleted, !inFlightParse, let wv = webView, let url = wv.url else { return }
        if shouldAbortSilentNavigation(to: url) {
            if !interactive { finish(result: nil) }
            return
        }
        let host = url.host?.lowercased() ?? ""
        guard url.scheme == "https", isTargetHost(host), notFoundChecks < 8 else { return }

        let script = #"""
        const { protocol, hostname, pathname } = location;
        if (protocol !== 'https:' || /^\/(login|signin|oauth|auth)/i.test(pathname)) return null;
        const ready = document.readyState;
        const inputs = document.querySelectorAll('input[type="email"], input[name="email"], input[type="password"]');
        const isLoginPage = Array.from(inputs).some(el => el.getClientRects().length > 0);
        if (isLoginPage) return { ready, isLoginPage: true };

        async function fetchJSON(path) {
          const controller = new AbortController();
          const timeout = setTimeout(() => controller.abort(), 2200);
          try {
            const response = await fetch(path, {
              credentials: 'include', mode: 'same-origin', redirect: 'error', signal: controller.signal
            });
            return response.ok ? await response.json() : null;
          } catch {
            return null;
          } finally {
            clearTimeout(timeout);
          }
        }

        let jsonPayload = null;
        let detectedEmail = '';
        if (provider === 'claude') {
          const [account, orgs] = await Promise.all([fetchJSON('/api/account'), fetchJSON('/api/organizations')]);
          detectedEmail = account?.email_address || account?.email || '';
          const orgList = Array.isArray(orgs) ? orgs.filter(o => typeof o?.uuid === 'string' && o.uuid) : [];
          const org = orgList.find(o => Array.isArray(o.capabilities) && o.capabilities.includes('api')) || orgList[0];
          if (org?.uuid) {
            const prefix = '/api/organizations/' + encodeURIComponent(org.uuid);
            for (const suffix of ['/prepaid/credits', '/credits', '/billing/credits']) {
              const data = await fetchJSON(prefix + suffix);
              if (data && typeof data === 'object' && Object.keys(data).length) {
                jsonPayload = data;
                break;
              }
            }
          }
        }

        const bodyText = document.body ? (document.body.innerText || '').slice(0, 16000) : '';
        if (!detectedEmail) {
          detectedEmail = bodyText.match(/[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}/i)?.[0] || '';
        }
        return { ready, isLoginPage: false, pathname, detectedEmail, jsonPayload, bodyText };
        """#

        inFlightParse = true
        wv.callAsyncJavaScript(
            script,
            arguments: ["provider": provider],
            in: nil,
            in: .defaultClient
        ) { [weak self] result in
            guard let self, !self.isCompleted else { return }
            self.inFlightParse = false
            guard wv.url == url, case .success(let value) = result, let page = value as? [String: Any] else { return }
            if page["isLoginPage"] as? Bool == true {
                self.statusLabel?.stringValue = self.initialBanner
                if !self.interactive { self.finish(result: nil) }
                return
            }
            let pathname = (page["pathname"] as? String ?? "").lowercased()
            let onBillingRoute: Bool = {
                switch self.provider {
                case "codex": return pathname.contains("/billing")
                case "claude": return pathname.contains("/billing") || pathname.contains("/spending")
                default: return pathname.contains("/billing")
                }
            }()
            if !onBillingRoute, page["ready"] as? String == "complete", !self.redirectedToTarget, !wv.isLoading {
                self.redirectedToTarget = true
                if let targetURL = URL(string: self.targetURLString) {
                    wv.load(URLRequest(url: targetURL))
                }
                return
            }
            guard let bodyText = page["bodyText"] as? String else { return }
            var payload: [String: Any] = [
                "detected_email": page["detectedEmail"] as? String ?? "",
                "body_text": bodyText,
            ]
            if let jp = page["jsonPayload"], !(jp is NSNull) {
                payload["json_payload"] = jp
            }
            self.submit(payload, complete: page["ready"] as? String == "complete")
        }
    }

    private func submit(_ payload: [String: Any], complete: Bool) {
        guard let encodedId = accountId.addingPercentEncoding(withAllowedCharacters: .alphanumerics),
              let url = URL(string: "http://127.0.0.1:4747/api/accounts/\(encodedId)/api-credits/web-balance-parse"),
              let body = try? JSONSerialization.data(withJSONObject: payload) else { return }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 5)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = body
        inFlightParse = true
        parseTask = URLSession.shared.dataTask(with: request) { [weak self] data, response, _ in
            DispatchQueue.main.async {
                guard let self, !self.isCompleted else { return }
                self.parseTask = nil
                self.inFlightParse = false
                guard let http = response as? HTTPURLResponse, http.statusCode == 200, let data,
                      let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return }
                self.handleParseResult(obj, complete: complete)
            }
        }
        parseTask?.resume()
    }

    private func handleParseResult(_ obj: [String: Any], complete: Bool) {
        switch obj["status"] as? String {
        case "matched":
            matchedResult = obj
            guard interactive else { finish(result: obj); return }
            inFlightParse = true
            let rem = obj["remaining_usd"] as? Double ?? 0
            statusLabel?.stringValue = String(format: "✅ 실제 API 크레딧 잔액 동기화 완료! ($%.2f 남음)", rem)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.45) { [weak self] in self?.finish(result: obj) }
        case "email_mismatch":
            guard interactive else { finish(result: obj); return }
            notFoundChecks = 0
            let expected = obj["expected_email"] as? String ?? email ?? accountId
            let detected = obj["detected_email"] as? String ?? "?"
            statusLabel?.stringValue = "⚠️ 다른 계정(\(detected))으로 로그인되어 있습니다 — \(expected) 계정으로 전환해 주세요"
        case "not_found" where complete:
            notFoundChecks += 1
            if notFoundChecks >= 8 {
                guard interactive else { finish(result: obj); return }
                statusLabel?.stringValue = "ℹ️ 크레딧 잔액을 찾지 못했습니다 — Credit Grants / Billing 화면을 열어두면 자동 인식합니다"
            }
        default:
            break
        }
    }
}

private struct ExportDestination {
    let finalURL: URL
    let tempURL: URL
    private let replacingExisting: Bool

    init(_ url: URL) {
        finalURL = url
        tempURL = url.deletingLastPathComponent().appendingPathComponent(".nocap-tmp-" + UUID().uuidString)
        replacingExisting = FileManager.default.fileExists(atPath: url.path)
    }

    func publish() throws {
        if replacingExisting {
            _ = try FileManager.default.replaceItemAt(finalURL, withItemAt: tempURL)
        } else {
            try FileManager.default.moveItem(at: tempURL, to: finalURL)
        }
    }

    func discard() {
        try? FileManager.default.removeItem(at: tempURL)
    }
}

enum BackendHealth: Equatable {
    case ready, down, portConflict
    case stale(pid: pid_t?)
}

@MainActor
final class NocapVoiceBridge: NSObject, WKScriptMessageHandler, AVSpeechSynthesizerDelegate {
    // Delegate events identify the playback even if AVFoundation copies its utterance.
    private final class ReplySynthesizer: AVSpeechSynthesizer {
        let playbackToken = UUID()
    }
    private weak var webView: WKWebView?
    private var engine: AVAudioEngine?
    private var configObserver: NSObjectProtocol?
    private var synthesizer: ReplySynthesizer?
    private var currentSpeechId: String?

    private var sessionId = 0
    private var requestId: String?
    private var recognizer: SFSpeechRecognizer?
    private var request: SFSpeechAudioBufferRecognitionRequest?
    private var task: SFSpeechRecognitionTask?
    private var analyzerCleanup: ((Bool) -> Void)?
    private var hasActiveTranscriber = false
    private var hasTap = false
    private var latestTranscript = ""
    private var isStopping = false
    private var extendedStopOnce = false
    private var finishAutoSend = false
    private var silenceTimer: DispatchWorkItem?
    private var stopDeadline: DispatchWorkItem?

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        let origin = message.frameInfo.securityOrigin
        guard message.frameInfo.isMainFrame, origin.protocol == "http",
              origin.host == "127.0.0.1" || origin.host == "localhost",
              origin.port == (NocapEndpoint.base.port ?? 4747),
              let body = message.body as? [String: Any], let action = body["action"] as? String else { return }
        webView = message.webView
        let id = body["requestId"] as? String ?? ""
        let lang = body["lang"] as? String ?? "ko-KR"
        switch action {
        case "start":
            stopSpeaking()
            clearRecognition()
            requestId = id
            finishAutoSend = body["autoSendOnSilence"] as? Bool ?? false
            authorizeAndStart(lang, sessionId)
        case "stop" where id == requestId:
            stopAndCommit(autoSend: body["autoSend"] as? Bool ?? false)
        case "setAutoSendOnSilence" where id == requestId && !isStopping:
            finishAutoSend = body["autoSendOnSilence"] as? Bool ?? false
            resetSilenceTimer()
        case "cancel" where id == requestId:
            finish(["type": "cancelled"])
        case "speak":
            if let speechId = body["id"] as? String, let text = body["text"] as? String {
                speak(speechId, text: text, lang: lang)
            }
        case "stopSpeak":
            stopSpeaking()
        default: break
        }
    }

    private func emit(_ event: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: event),
              let json = String(data: data, encoding: .utf8) else { return }
        // Check the destination too: a navigation may commit while WebKit queues this evaluation.
        let port = NocapEndpoint.base.port ?? 4747
        webView?.evaluateJavaScript("""
            if (location.origin === 'http://127.0.0.1:\(port)' || location.origin === 'http://localhost:\(port)') {
                window.__nocapVoiceEvent && window.__nocapVoiceEvent(\(json))
            }
            """, completionHandler: nil)
    }

    private func emitRecognition(_ event: [String: Any]) {
        guard let requestId else { return }
        var payload = event
        payload["sessionId"] = sessionId
        payload["requestId"] = requestId
        emit(payload)
    }

    private nonisolated static func joinSpeechSegments(_ a: String, _ b: String) -> String {
        let left = a.trimmingCharacters(in: .whitespaces)
        let right = b.trimmingCharacters(in: .whitespaces)
        if left.isEmpty { return right }
        if right.isEmpty { return left }
        return "\(left) \(right)"
    }

    private func authorizeAndStart(_ lang: String, _ sid: Int) {
        Task { @MainActor [weak self] in
            guard self?.sessionId == sid else { return }
            let micAllowed = await AVCaptureDevice.requestAccess(for: .audio)
            guard let self, self.sessionId == sid else { return }
            guard micAllowed else {
                self.finish(["type": "error", "code": "not-allowed"])
                return
            }
            // Prefer macOS 26+ standalone on-device SpeechAnalyzer/SpeechTranscriber:
            // works 100% locally even when Siri and macOS Dictation are disabled in System Settings.
            if #available(macOS 26.0, *), SpeechTranscriber.isAvailable {
                await self.beginSpeechAnalyzer(lang, sid)
                return
            }
            var status = SFSpeechRecognizer.authorizationStatus()
            if status == .notDetermined {
                status = await withCheckedContinuation { continuation in
                    SFSpeechRecognizer.requestAuthorization { @Sendable status in continuation.resume(returning: status) }
                }
            }
            guard self.sessionId == sid else { return }
            guard status == .authorized else {
                self.finish(["type": "error", "code": "not-allowed"])
                return
            }
            self.beginLegacyRecognition(lang, sid)
        }
    }

    @available(macOS 26.0, *)
    private nonisolated static func analyzerAudioTap(
        targetFormat: AVAudioFormat?,
        continuation: AsyncStream<AnalyzerInput>.Continuation,
        report: @escaping @Sendable (Double) -> Void
    ) -> AVAudioNodeTapBlock {
        var lastSample: TimeInterval = 0
        var converter: AVAudioConverter?
        var converterSourceFormat: AVAudioFormat?
        return { buffer, _ in
            guard buffer.frameLength > 0 else { return }
            let now = ProcessInfo.processInfo.systemUptime
            if now - lastSample >= 0.05, let samples = buffer.floatChannelData?[0] {
                lastSample = now
                var energy: Float = 0
                for i in 0..<Int(buffer.frameLength) {
                    let value = samples[i * buffer.stride]
                    energy += value * value
                }
                let db = 10 * log10(max(1e-10, Double(energy) / Double(buffer.frameLength)))
                let level = max(0, min(1, (db + 50) / 50))
                report((level * 100).rounded() / 100)
            }
            if let dstFormat = targetFormat, buffer.format != dstFormat {
                if converter == nil || converterSourceFormat != buffer.format {
                    converter = AVAudioConverter(from: buffer.format, to: dstFormat)
                    converterSourceFormat = buffer.format
                }
                guard let conv = converter else { return }
                let ratio = dstFormat.sampleRate / max(1, buffer.format.sampleRate)
                let outCap = AVAudioFrameCount(ceil(Double(buffer.frameLength) * ratio)) + 32
                guard let outBuf = AVAudioPCMBuffer(pcmFormat: dstFormat, frameCapacity: outCap) else { return }
                var fed = false
                var err: NSError?
                conv.convert(to: outBuf, error: &err) { _, status in
                    if fed {
                        status.pointee = .noDataNow
                        return nil
                    }
                    fed = true
                    status.pointee = .haveData
                    return buffer
                }
                if err == nil, outBuf.frameLength > 0 {
                    continuation.yield(AnalyzerInput(buffer: outBuf))
                }
            } else {
                guard let copy = AVAudioPCMBuffer(pcmFormat: buffer.format, frameCapacity: buffer.frameLength) else { return }
                copy.frameLength = buffer.frameLength
                if let src = buffer.audioBufferList.pointee.mBuffers.mData,
                   let dst = copy.audioBufferList.pointee.mBuffers.mData {
                    memcpy(dst, src, Int(buffer.audioBufferList.pointee.mBuffers.mDataByteSize))
                    continuation.yield(AnalyzerInput(buffer: copy))
                }
            }
        }
    }

    @available(macOS 26.0, *)
    private func beginSpeechAnalyzer(_ lang: String, _ sid: Int) async {
        var resolvedLocale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: lang))
        if resolvedLocale == nil {
            resolvedLocale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: "en-US"))
        }
        guard let locale = resolvedLocale else {
            beginLegacyRecognition(lang, sid)
            return
        }
        guard sessionId == sid else { return }
        let transcriber = SpeechTranscriber(
            locale: locale,
            transcriptionOptions: [],
            reportingOptions: [.volatileResults],
            attributeOptions: []
        )
        if await AssetInventory.status(forModules: [transcriber]) != .installed {
            do {
                if let installReq = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
                    try await installReq.downloadAndInstall()
                }
            } catch {
                guard sessionId == sid else { return }
                finish(["type": "error", "code": "unavailable"])
                return
            }
        }
        guard sessionId == sid else { return }
        let analyzer = SpeechAnalyzer(modules: [transcriber])
        let targetFormat = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber])
        guard sessionId == sid else { return }

        let (stream, continuation) = AsyncStream<AnalyzerInput>.makeStream()
        let resultsTask = Task { @MainActor [weak self] in
            var committed = ""
            do {
                for try await result in transcriber.results {
                    guard let self, self.sessionId == sid else { return }
                    let chunk = String(result.text.characters)
                    let full: String
                    if result.isFinal {
                        committed = Self.joinSpeechSegments(committed, chunk)
                        full = committed
                    } else {
                        full = Self.joinSpeechSegments(committed, chunk)
                    }
                    let changed = full != self.latestTranscript
                    self.latestTranscript = full
                    self.emitRecognition(["type": "result", "text": full, "isFinal": false])
                    if changed {
                        if self.isStopping && !self.extendedStopOnce {
                            self.extendedStopOnce = true
                            self.scheduleStopDeadline(afterMs: 140)
                        } else {
                            self.resetSilenceTimer()
                        }
                    }
                }
                guard let self, self.sessionId == sid else { return }
                self.finishTranscript()
            } catch {
                guard let self, self.sessionId == sid else { return }
                if Task.isCancelled || self.isStopping || !self.latestTranscript.isEmpty {
                    self.finishTranscript()
                } else {
                    self.finish(["type": "error", "code": "recognition-failed"])
                }
            }
        }
        var finalized = false
        analyzerCleanup = { graceful in
            guard !finalized else { return }
            finalized = true
            continuation.finish()
            if graceful {
                Task { try? await analyzer.finalizeAndFinishThroughEndOfInput() }
            } else {
                resultsTask.cancel()
                Task { await analyzer.cancelAndFinishNow() }
            }
        }
        hasActiveTranscriber = true
        do {
            try await analyzer.start(inputSequence: stream)
        } catch {
            guard sessionId == sid else { return }
            finish(["type": "error", "code": "recognition-failed"])
            return
        }
        guard sessionId == sid else { return }

        guard startAudioEngine(sid: sid, tapBlock: Self.analyzerAudioTap(
            targetFormat: targetFormat,
            continuation: continuation
        ) { [weak self] level in
            DispatchQueue.main.async {
                guard let self, self.sessionId == sid, !self.isStopping else { return }
                self.emitRecognition(["type": "level", "level": level])
            }
        }) else { return }

        emitRecognition(["type": "listening"])
    }

    // The tap runs on the audio thread. Only meter samples cross over to the UI thread.
    private nonisolated static func audioTap(_ request: SFSpeechAudioBufferRecognitionRequest,
                                             report: @escaping @Sendable (Double) -> Void) -> AVAudioNodeTapBlock {
        var lastSample: TimeInterval = 0
        return { buffer, _ in
            request.append(buffer)
            let now = ProcessInfo.processInfo.systemUptime
            guard now - lastSample >= 0.05, let samples = buffer.floatChannelData?[0],
                  buffer.frameLength > 0 else { return }
            lastSample = now
            var energy: Float = 0
            for i in 0..<Int(buffer.frameLength) {
                let value = samples[i * buffer.stride]
                energy += value * value
            }
            let db = 10 * log10(max(1e-10, Double(energy) / Double(buffer.frameLength)))
            let level = max(0, min(1, (db + 50) / 50))
            report((level * 100).rounded() / 100)
        }
    }

    private func startAudioEngine(sid: Int, tapBlock: @escaping AVAudioNodeTapBlock) -> Bool {
        let eng = AVAudioEngine()
        engine = eng
        let input = eng.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.channelCount > 0, format.sampleRate > 0 else {
            finish(["type": "error", "code": "audio-capture"])
            return false
        }
        configObserver = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange,
            object: eng,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.sessionId == sid else { return }
                if self.isStopping || !self.latestTranscript.isEmpty {
                    self.finishTranscript()
                } else {
                    self.finish(["type": "error", "code": "audio-capture"])
                }
            }
        }
        // Pass nil format so AVAudioEngine binds to the live hardware bus format without sample-rate NSExceptions.
        input.installTap(onBus: 0, bufferSize: 1024, format: nil, block: tapBlock)
        hasTap = true
        do {
            eng.prepare()
            try eng.start()
            return true
        } catch {
            finish(["type": "error", "code": "audio-capture"])
            return false
        }
    }

    private func beginLegacyRecognition(_ lang: String, _ sid: Int) {
        guard let recognizer = SFSpeechRecognizer(locale: Locale(identifier: lang)) ?? SFSpeechRecognizer(),
              recognizer.isAvailable else {
            finish(["type": "error", "code": "unavailable"])
            return
        }
        self.recognizer = recognizer
        let req = SFSpeechAudioBufferRecognitionRequest()
        request = req
        req.shouldReportPartialResults = true
        req.requiresOnDeviceRecognition = recognizer.supportsOnDeviceRecognition
        if #available(macOS 13.0, *) { req.addsPunctuation = true }

        guard startAudioEngine(sid: sid, tapBlock: Self.audioTap(req) { [weak self] level in
            DispatchQueue.main.async {
                guard let self, self.sessionId == sid, !self.isStopping else { return }
                self.emitRecognition(["type": "level", "level": level])
            }
        }) else { return }

        hasActiveTranscriber = true
        emitRecognition(["type": "listening"])
        task = recognizer.recognitionTask(with: req) { @Sendable [weak self] result, error in
            let text = result?.bestTranscription.formattedString
            let final = result?.isFinal == true
            let nsError = error as NSError?
            DispatchQueue.main.async {
                guard let self, self.sessionId == sid else { return }
                if let text {
                    let changed = text != self.latestTranscript
                    self.latestTranscript = text
                    self.emitRecognition(["type": "result", "text": text, "isFinal": final])
                    if final {
                        self.finishTranscript()
                        return
                    }
                    if changed {
                        if self.isStopping && !self.extendedStopOnce {
                            self.extendedStopOnce = true
                            self.scheduleStopDeadline(afterMs: 140)
                        } else {
                            self.resetSilenceTimer()
                        }
                    }
                }
                if let nsError {
                    let desc = nsError.localizedDescription.lowercased()
                    if (nsError.domain == "kLSRErrorDomain" && nsError.code == 201)
                        || desc.contains("siri and dictation are disabled") {
                        self.finish(["type": "error", "code": "dictation-disabled"])
                        return
                    }
                    let quietSilence = nsError.code == 1110 || nsError.code == 203 || nsError.code == 216
                        || desc.contains("no speech") || desc.contains("cancel")
                    if self.isStopping || !self.latestTranscript.isEmpty || quietSilence {
                        self.finishTranscript()
                    } else {
                        self.finish(["type": "error", "code": "recognition-failed"])
                    }
                }
            }
        }
    }

    private func resetSilenceTimer() {
        silenceTimer?.cancel()
        guard finishAutoSend, !isStopping, !latestTranscript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        let sid = sessionId
        let timer = DispatchWorkItem { [weak self] in
            guard let self, self.sessionId == sid else { return }
            self.stopAndCommit(autoSend: true)
        }
        silenceTimer = timer
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.4, execute: timer)
    }

    private func stopInput(gracefulAnalyzer: Bool) {
        if let obs = configObserver {
            NotificationCenter.default.removeObserver(obs)
            configObserver = nil
        }
        if let eng = engine {
            if eng.isRunning { eng.stop() }
            if hasTap {
                eng.inputNode.removeTap(onBus: 0)
                hasTap = false
                request?.endAudio()
            }
        }
        engine = nil
        analyzerCleanup?(gracefulAnalyzer)
        if !gracefulAnalyzer { analyzerCleanup = nil }
    }

    private func scheduleStopDeadline(afterMs: Int) {
        stopDeadline?.cancel()
        let sid = sessionId
        let deadline = DispatchWorkItem { [weak self] in
            guard let self, self.sessionId == sid else { return }
            self.finishTranscript()
        }
        stopDeadline = deadline
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(afterMs), execute: deadline)
    }

    private func stopAndCommit(autoSend: Bool) {
        guard !isStopping else { return }
        isStopping = true
        extendedStopOnce = false
        finishAutoSend = autoSend
        silenceTimer?.cancel()
        stopInput(gracefulAnalyzer: true)
        guard hasActiveTranscriber else { finishTranscript(); return } // Still waiting for permission/setup.
        scheduleStopDeadline(afterMs: 260)
    }

    private func finishTranscript() {
        finish(["type": "end", "text": latestTranscript, "autoSend": finishAutoSend])
    }

    private func finish(_ event: [String: Any]) {
        emitRecognition(event)
        clearRecognition()
    }

    private func clearRecognition() {
        sessionId += 1
        requestId = nil
        silenceTimer?.cancel()
        silenceTimer = nil
        stopDeadline?.cancel()
        stopDeadline = nil
        stopInput(gracefulAnalyzer: false)
        analyzerCleanup = nil
        hasActiveTranscriber = false
        task?.cancel()
        task = nil
        request = nil
        recognizer = nil
        latestTranscript = ""
        isStopping = false
        extendedStopOnce = false
    }

    func stopAll() {
        if requestId != nil { finish(["type": "cancelled"]) }
        stopSpeaking()
    }

    private func speak(_ id: String, text: String, lang: String) {
        stopAll()
        let prefix = lang.split(separator: "-").first?.lowercased()
        let voices = AVSpeechSynthesisVoice.speechVoices().filter {
            $0.language.split(separator: "-").first?.lowercased() == prefix
        }
        guard let voice = voices.max(by: {
            ($0.quality.rawValue, $0.language == lang ? 1 : 0) < ($1.quality.rawValue, $1.language == lang ? 1 : 0)
        }) ?? AVSpeechSynthesisVoice(language: lang) else {
            emit(["type": "tts_error", "id": id])
            return
        }
        let line = AVSpeechUtterance(string: text)
        line.voice = voice
        line.rate = AVSpeechUtteranceDefaultSpeechRate
        currentSpeechId = id
        let speaker = ReplySynthesizer()
        speaker.delegate = self
        synthesizer = speaker
        speaker.speak(line)
    }

    private func stopSpeaking() {
        guard let id = currentSpeechId else { return }
        emit(["type": "tts_end", "id": id])
        currentSpeechId = nil
        synthesizer?.delegate = nil
        synthesizer?.stopSpeaking(at: .immediate)
        synthesizer = nil
    }

    private nonisolated func speechEvent(_ type: String, _ sender: AVSpeechSynthesizer) {
        guard let token = (sender as? ReplySynthesizer)?.playbackToken else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.synthesizer?.playbackToken == token, let id = self.currentSpeechId else { return }
            self.emit(["type": type, "id": id])
            if type != "tts_start" {
                self.currentSpeechId = nil
                self.synthesizer = nil
            }
        }
    }

    nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didStart utterance: AVSpeechUtterance) {
        speechEvent("tts_start", synthesizer)
    }
    nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance) {
        speechEvent("tts_end", synthesizer)
    }
    nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance) {
        speechEvent("tts_error", synthesizer)
    }
}

final class WebNavigationDelegate: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler, WKDownloadDelegate {
    let voiceBridge = NocapVoiceBridge()
    private var retryCount = 0
    private var retryPending = false
    /// Bumped on every successful load so a retry queued before it never reloads a healthy page.
    private var loadGeneration = 0
    /// The load generation the most recent failure belongs to.
    private var retryGeneration = 0
    private var healAttempts = 0
    private var activeDownloads: [WKDownload] = []
    private var exportDestinations: [ObjectIdentifier: ExportDestination] = [:]
    private var cancelledDownloads = Set<ObjectIdentifier>()
    var checkBackend: ((@escaping (BackendHealth) -> Void) -> Void)?
    private var backendProblem: String?
    var onDashboardFinished: (() -> Void)?
    var onSyncRequested: (() -> Void)?
    var onClaudeBillingRequested: ((String, String?, Bool, String?) -> Void)?
    var onGoogleBillingRequested: ((String, String?, Bool) -> Void)?
    var onApiCreditBalanceRequested: ((String, String, String?, Bool) -> Void)?
    var onBackendBroken: ((@escaping () -> Void) -> Void)?
    /// Asked (rate-limited by the owner) to make sure the server is up while the page keeps failing to load.
    var onBackendUnreachable: (() -> Void)?

    static func isLocalNocapURL(_ url: URL) -> Bool {
        let host = url.host?.lowercased() ?? ""
        return url.scheme?.lowercased() == "http"
            && (host == "127.0.0.1" || host == "localhost")
            && url.port == 4747
    }

    /// Only the dashboard's own files may be saved: its blob:/data: exports and its own HTTP endpoints.
    private static func isLocalDownloadSource(_ url: URL) -> Bool {
        switch url.scheme?.lowercased() ?? "" {
        case "data":
            return true
        case "blob":
            let raw = url.absoluteString.lowercased()
            return raw.hasPrefix("blob:http://127.0.0.1:4747/") || raw.hasPrefix("blob:http://localhost:4747/")
        default:
            return isLocalNocapURL(url)
        }
    }

    func loadDashboard(in webView: WKWebView) {
        let req = URLRequest(url: NocapEndpoint.base, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)
        webView.load(req)
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        let body = message.body as? [String: Any]
        if message.name == "nocapClaudeBilling" || (message.name == "nocapSync" && body?["action"] as? String == "syncClaudeBilling") {
            guard message.frameInfo.isMainFrame,
                  let originURL = message.frameInfo.request.url, Self.isLocalNocapURL(originURL),
                  let body, let accountId = body["accountId"] as? String, !accountId.isEmpty else { return }
            let email = body["email"] as? String
            let interactive = body["interactive"] as? Bool ?? true
            let expectedOrgUuid = body["expectedOrgUuid"] as? String
            DispatchQueue.main.async { [weak self] in
                self?.onClaudeBillingRequested?(accountId, email, interactive, expectedOrgUuid)
            }
            return
        }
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
        } else if message.name == "nocapApiCreditBalance" {
            guard message.frameInfo.isMainFrame,
                  let originURL = message.frameInfo.request.url, Self.isLocalNocapURL(originURL),
                  let body = message.body as? [String: Any],
                  let accountId = body["accountId"] as? String, !accountId.isEmpty,
                  let provider = body["provider"] as? String, !provider.isEmpty else { return }
            let email = body["email"] as? String
            let interactive = (body["interactive"] as? Bool) ?? true
            DispatchQueue.main.async { [weak self] in
                self?.onApiCreditBalanceRequested?(accountId, provider, email, interactive)
            }
        }
    }

    private func openSafeExternalURL(_ url: URL) {
        guard let scheme = url.scheme?.lowercased(), scheme == "https" || scheme == "http" else {
            return
        }
        NSWorkspace.shared.open(url)
    }

    @available(macOS 12.0, *)
    func webView(
        _ webView: WKWebView,
        requestMediaCapturePermissionFor origin: WKSecurityOrigin,
        initiatedByFrame frame: WKFrameInfo,
        type: WKMediaCaptureType,
        decisionHandler: @escaping (WKPermissionDecision) -> Void
    ) {
        let localHost = origin.host == "127.0.0.1" || origin.host == "localhost"
        let expectedPort = NocapEndpoint.base.port ?? 4747
        let allowed = frame.isMainFrame
            && origin.`protocol` == "http"
            && origin.port == expectedPort
            && localHost
            && type == .microphone
        decisionHandler(allowed ? .grant : .deny)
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
        // `<a download href="blob:…">` ("Save as .md") arrives here: hand it to WKDownload instead of cancelling.
        if navigationAction.shouldPerformDownload, Self.isLocalDownloadSource(url) {
            decisionHandler(.download)
            return
        }
        let scheme = url.scheme?.lowercased() ?? ""
        if Self.isLocalNocapURL(url) {
            guard navigationAction.targetFrame?.isMainFrame == true else {
                decisionHandler(.allow)
                return
            }
            // localhost can resolve to a different IPv6 listener. Use the probed address.
            if url.host != NocapEndpoint.base.host {
                decisionHandler(.cancel)
                var components = URLComponents(url: url, resolvingAgainstBaseURL: false)
                components?.host = NocapEndpoint.base.host
                if let canonicalURL = components?.url {
                    var request = navigationAction.request
                    request.url = canonicalURL
                    webView.load(request)
                }
                return
            }
            guard let checkBackend = checkBackend else {
                decisionHandler(.cancel)
                return
            }
            checkBackend { health in
                if health == .ready {
                    self.backendProblem = nil
                    decisionHandler(.allow)
                    return
                }
                decisionHandler(.cancel)
                let message: String
                switch health {
                case .portConflict:
                    message = "Another service is using port 4747. Free the port to open nocap."
                case .stale:
                    message = "Could not verify a healthy nocap backend on port 4747."
                default:
                    message = "Waiting for nocap to start on port 4747."
                }
                if self.backendProblem != message {
                    self.backendProblem = message
                    webView.loadHTMLString("<h2>nocap</h2><p>\(message)</p>", baseURL: nil)
                } else {
                    self.scheduleRetry(webView)
                }
            }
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
        if navigationResponse.isForMainFrame, let http = navigationResponse.response as? HTTPURLResponse {
            guard let url = http.url, Self.isLocalNocapURL(url), url.host == NocapEndpoint.base.host else {
                decisionHandler(.cancel)
                return
            }
        }
        if navigationResponse.isForMainFrame,
           let http = navigationResponse.response as? HTTPURLResponse,
           let host = http.url?.host,
           (host == "127.0.0.1" || host == "localhost"),
           http.statusCode >= 400,
           healAttempts < 3 {
            healAttempts += 1
            decisionHandler(.cancel)
            if let heal = onBackendBroken {
                heal { [weak self, weak webView] in
                    DispatchQueue.main.async {
                        guard let self = self, let webView = webView else { return }
                        self.loadDashboard(in: webView)
                    }
                }
            } else {
                scheduleRetry(webView)
            }
            return
        }
        // A local response the page cannot render (attachment / unknown MIME type) is a file export.
        if let http = navigationResponse.response as? HTTPURLResponse,
           let responseURL = http.url,
           Self.isLocalNocapURL(responseURL),
           (200...299).contains(http.statusCode) {
            let disposition = (http.value(forHTTPHeaderField: "Content-Disposition") ?? "").lowercased()
            if disposition.hasPrefix("attachment") || !navigationResponse.canShowMIMEType {
                decisionHandler(.download)
                return
            }
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        if backendProblem != nil {
            scheduleRetry(webView)
            return
        }
        retryCount = 0
        healAttempts = 0
        loadGeneration &+= 1
        if let url = webView.url, Self.isLocalNocapURL(url) {
            onDashboardFinished?()
        }
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        voiceBridge.stopAll()
    }

    /// The WebContent process was killed (memory pressure, long sleep): the window is blank until reloaded.
    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        voiceBridge.stopAll()
        retryCount = 0
        loadGeneration &+= 1
        loadDashboard(in: webView)
    }

    // MARK: Downloads

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
        track(download)
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) {
        track(download)
    }

    private func track(_ download: WKDownload) {
        download.delegate = self
        activeDownloads.append(download)
    }

    private func forget(_ download: WKDownload) {
        activeDownloads.removeAll { $0 === download }
        cancelledDownloads.remove(ObjectIdentifier(download))
    }

    func download(
        _ download: WKDownload,
        decideDestinationUsing response: URLResponse,
        suggestedFilename: String,
        completionHandler: @escaping (URL?) -> Void
    ) {
        let cleaned = (suggestedFilename as NSString).lastPathComponent
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let panel = NSSavePanel()
        panel.nameFieldStringValue = cleaned.isEmpty || cleaned == "/" ? "nocap-export" : cleaned
        panel.canCreateDirectories = true
        panel.isExtensionHidden = false
        panel.directoryURL = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
        let finish: (NSApplication.ModalResponse) -> Void = { [weak self] response in
            guard let self = self, response == .OK, let destination = panel.url else {
                self?.cancelledDownloads.insert(ObjectIdentifier(download))
                completionHandler(nil)
                return
            }
            let export = ExportDestination(destination)
            self.exportDestinations[ObjectIdentifier(download)] = export
            completionHandler(export.tempURL)
        }
        if let win = download.webView?.window, win.isVisible {
            panel.beginSheetModal(for: win, completionHandler: finish)
        } else {
            finish(panel.runModal())
        }
    }

    func downloadDidFinish(_ download: WKDownload) {
        defer { forget(download) }
        guard let export = exportDestinations.removeValue(forKey: ObjectIdentifier(download)) else { return }
        do {
            try export.publish()
        } catch {
            export.discard()
            showExportError(error, window: download.webView?.window)
        }
    }

    func download(_ download: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        let cancelledByUser = cancelledDownloads.contains(ObjectIdentifier(download))
            || (error as NSError).code == NSURLErrorCancelled
        exportDestinations.removeValue(forKey: ObjectIdentifier(download))?.discard()
        forget(download)
        guard !cancelledByUser else { return }
        showExportError(error, window: download.webView?.window)
    }

    private func showExportError(_ error: Error, window: NSWindow?) {
        let alert = NSAlert()
        alert.messageText = "Couldn't save the file"
        alert.informativeText = error.localizedDescription
        alert.alertStyle = .warning
        alert.addButton(withTitle: "OK")
        if let win = window, win.isVisible {
            alert.beginSheetModal(for: win, completionHandler: nil)
        } else {
            alert.runModal()
        }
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

    /// Retry forever with capped exponential backoff: 0.5s for the first six tries (a normal cold boot
    /// is up well inside that), then 1s, 2s, 4s, 8s and every 8s after, so a slow start never strands a
    /// blank window.
    private func scheduleRetry(_ webView: WKWebView) {
        retryGeneration = loadGeneration
        guard !retryPending else { return }
        retryPending = true
        let attempt = retryCount
        retryCount = min(retryCount + 1, 1_000)
        let delay = attempt < 6 ? 0.5 : min(8.0, pow(2.0, Double(attempt - 6)))
        if attempt >= 6, attempt % 3 == 0 {
            onBackendUnreachable?()
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self, weak webView] in
            guard let self = self else { return }
            self.retryPending = false
            // A load already in flight reports its own outcome (and re-arms this retry if it fails).
            guard let webView = webView, self.retryGeneration == self.loadGeneration, !webView.isLoading else { return }
            self.loadDashboard(in: webView)
        }
    }
}

// MARK: - AppDelegate

private enum PendingWebAction {
    case openThread(String)
    case newChat
    case pairing
    case sessions
    case settings(String, checkUpdate: Bool)

    private func literal(_ value: String) -> String {
        // Encoding a Swift string always produces a valid UTF-8 JSON literal.
        String(decoding: try! JSONEncoder().encode(value), as: UTF8.self)
    }

    var script: String {
        let hook: String
        let arguments: String
        switch self {
        case .openThread(let id):
            (hook, arguments) = ("__nocapOpenThread", literal(id))
        case .newChat:
            (hook, arguments) = ("__nocapNewChat", "")
        case .pairing:
            (hook, arguments) = ("__nocapOpenPairing", "")
        case .sessions:
            (hook, arguments) = ("__nocapOpenView", "'sessions'")
        case .settings(let tab, let checkUpdate):
            (hook, arguments) = ("__nocapOpenSettings", "\(literal(tab)), \(checkUpdate)")
        }
        return "typeof window.\(hook) === 'function' ? (window.\(hook)(\(arguments)), true) : false"
    }
}

private struct WebActionQueue {
    private var actions: [PendingWebAction] = []
    private var inFlight = false

    mutating func append(_ action: PendingWebAction) {
        actions.append(action)
    }

    mutating func beginDelivery() -> PendingWebAction? {
        guard !inFlight, let action = actions.first else { return nil }
        inFlight = true
        return action
    }

    mutating func finishDelivery(handled: Bool) {
        if handled { actions.removeFirst() }
        inFlight = false
    }
}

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
    private var activeClaudeBillingSyncs: [String: ClaudeBillingSyncController] = [:]
    private var lastSilentClaudeBillingSync: [String: Date] = [:]
    private var activeGoogleBillingSyncs: [String: GoogleBillingSyncController] = [:]
    private var lastSilentGoogleBillingSync: [String: Date] = [:]
    private var activeApiCreditBalanceSyncs: [String: ApiCreditBalanceSyncController] = [:]
    private var lastSilentApiCreditBalanceSync: [String: Date] = [:]
    private static let apiCreditWebSyncPairedKey = "nocap.apiCreditWebSyncPairedAccounts"
    private var suppressReopenUntil = Date.distantPast
    private var pendingActions = WebActionQueue()
    private var pendingReopenWorkItem: DispatchWorkItem?
    private var pendingFocusWorkItems: [DispatchWorkItem] = []
    private var isDrainingNotifications = false
    /// Held while remote mobile access is on, a turn is running, or an auto-redeem banked reset is imminent
    /// (within 30m of trigger), so the Mac does not idle to sleep.
    private var sleepAssertion: NSObjectProtocol?
    private var lastUnreachableRecovery = Date.distantPast
    private static let pageZoomDefaultsKey = "nocap.pageZoom"
    private static let mainWindowAutosaveName = "nocap.main"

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
                    self.ensureBackendRunningLocked()
                }
            }
        }
        store.onKeepAwakeChange = { [weak self] keepAwake in
            self?.updateSleepAssertion(keepAwake: keepAwake)
        }
        store.onRemoteNeedsPairing = { [weak self] in
            self?.popover.performClose(nil)
            self?.openPairingInWindow()
        }
        NSWorkspace.shared.notificationCenter.addObserver(
            self,
            selector: #selector(handleSystemDidWake(_:)),
            name: NSWorkspace.didWakeNotification,
            object: nil
        )
        backendQueue.async { [weak self] in
            guard let self = self else { return }
            self.ensureBackendRunningLocked()
            DispatchQueue.main.async {
                self.syncAccessibilityStatus()
                self.store.startPolling()
                self.drainPendingNotifications()
            }
        }
        if !launchInBackground {
            openDashboardWindow()
        }
        notificationTimer = Timer.scheduledTimer(withTimeInterval: 3.0, repeats: true) { [weak self] _ in
            self?.drainPendingNotifications()
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 8.0) { [weak self] in
            self?.maybeRunSilentGoogleBillingSync()
            self?.maybeRunSilentClaudeBillingSync()
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 12.0) { [weak self] in
            self?.maybeRunSilentApiCreditBalanceSync()
        }
        Timer.scheduledTimer(withTimeInterval: 3600.0, repeats: true) { [weak self] _ in
            self?.maybeRunSilentGoogleBillingSync()
            self?.maybeRunSilentClaudeBillingSync()
        }
        Timer.scheduledTimer(withTimeInterval: 1800.0, repeats: true) { [weak self] _ in
            self?.maybeRunSilentApiCreditBalanceSync()
        }
    }

    // MARK: Sleep / wake

    private func updateSleepAssertion(keepAwake: Bool) {
        if keepAwake {
            guard sleepAssertion == nil else { return }
            sleepAssertion = ProcessInfo.processInfo.beginActivity(
                options: [.idleSystemSleepDisabled],
                reason: "nocap active background task (remote gateway, live turn, or expiring banked reset)"
            )
        } else if let assertion = sleepAssertion {
            ProcessInfo.processInfo.endActivity(assertion)
            sleepAssertion = nil
        }
    }

    @objc private func handleSystemDidWake(_ notification: Notification) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            // The server normally survives sleep: reconnect the page right away, then verify everything.
            self.reconnectWebView()
            self.backendQueue.async {
                self.lastBackendRestart = Date()
                self.ensureBackendRunningLocked()
                self.postRemoteEnsure()
                DispatchQueue.main.async {
                    self.store.refresh(forceBackend: false)
                    self.store.refreshKeepAwakeSignals()
                    self.drainPendingNotifications()
                    self.reconnectWebView()
                }
            }
        }
    }

    /// Asks the server to bring the remote listener and tunnel back after sleep. Any failure (including an
    /// older server without this route) is ignored; the next status poll shows the real state.
    private func postRemoteEnsure() {
        var req = URLRequest(url: NocapEndpoint.api("remote/ensure"))
        req.httpMethod = "POST"
        req.timeoutInterval = 30
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = Data("{}".utf8)
        URLSession.shared.dataTask(with: req) { [weak self] _, _, _ in
            DispatchQueue.main.async {
                self?.store.fetchRemoteStatus()
            }
        }.resume()
    }

    /// Forces the dashboard's WebSocket to reconnect now instead of waiting out its heartbeat backoff.
    private func reconnectWebView() {
        guard let wv = webView else { return }
        guard wv.url != nil else {
            webDelegate.loadDashboard(in: wv)
            return
        }
        let js = "typeof window.__nocapReconnect === 'function' ? (window.__nocapReconnect(), true) : (window.dispatchEvent(new Event('online')), false)"
        wv.evaluateJavaScript(js, completionHandler: nil)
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

    private func startClaudeBillingSync(accountId: String, email: String?, interactive: Bool, expectedOrgUuid: String? = nil) {
        if let existing = activeClaudeBillingSyncs[accountId] {
            guard interactive else { return }
            existing.onFinished = nil
            existing.cancel()
        }

        let account = store.dashboard?.accounts.first { $0.id == accountId }
        let controller = ClaudeBillingSyncController(accountId: accountId, email: email ?? account?.email, interactive: interactive)
        controller.expectedOrgUuid = expectedOrgUuid ?? account?.external_account_id
        activeClaudeBillingSyncs[accountId] = controller
        controller.onFinished = { [weak self, weak controller] result in
            guard let self, let controller, self.activeClaudeBillingSyncs[accountId] === controller else { return }
            self.activeClaudeBillingSyncs.removeValue(forKey: accountId)
            var payload = result ?? ["status": "cancelled"]
            payload["account_id"] = accountId
            if payload["status"] as? String == "matched" {
                self.store.refresh(forceBackend: false)
            }
            if let data = try? JSONSerialization.data(withJSONObject: payload),
               let jsonStr = String(data: data, encoding: .utf8) {
                let js = "typeof window.__nocapOnClaudeBillingSynced === 'function' && window.__nocapOnClaudeBillingSynced(\(jsonStr));"
                self.webView?.evaluateJavaScript(js, completionHandler: nil)
            }
        }
        controller.start()
    }

    private func maybeRunSilentClaudeBillingSync() {
        guard let dash = store.dashboard else { return }
        let now = Date()
        for acc in dash.accounts where acc.enabled && acc.provider == "claude" && acc.billing?.renewal_source != "manual" {
            guard activeClaudeBillingSyncs[acc.id] == nil else { continue }
            if let last = lastSilentClaudeBillingSync[acc.id], now.timeIntervalSince(last) < 12 * 3600 { continue }
            lastSilentClaudeBillingSync[acc.id] = now
            startClaudeBillingSync(accountId: acc.id, email: acc.email, interactive: false)
        }
    }

    private func markApiCreditWebSyncPaired(_ accountId: String) {
        var set = Set(UserDefaults.standard.stringArray(forKey: Self.apiCreditWebSyncPairedKey) ?? [])
        if set.insert(accountId).inserted {
            UserDefaults.standard.set(Array(set), forKey: Self.apiCreditWebSyncPairedKey)
        }
    }

    private func isApiCreditWebSyncPaired(_ accountId: String) -> Bool {
        let arr = UserDefaults.standard.stringArray(forKey: Self.apiCreditWebSyncPairedKey) ?? []
        return arr.contains(accountId)
    }

    private func startApiCreditBalanceSync(accountId: String, provider: String, email: String?, interactive: Bool) {
        if let existing = activeApiCreditBalanceSyncs[accountId] {
            guard interactive else { return }
            existing.onFinished = nil
            existing.cancel()
        }

        let account = store.dashboard?.accounts.first { $0.id == accountId }
        let controller = ApiCreditBalanceSyncController(
            accountId: accountId,
            provider: provider,
            email: email ?? account?.email,
            interactive: interactive
        )
        activeApiCreditBalanceSyncs[accountId] = controller
        controller.onFinished = { [weak self, weak controller] result in
            guard let self, let controller, self.activeApiCreditBalanceSyncs[accountId] === controller else { return }
            self.activeApiCreditBalanceSyncs.removeValue(forKey: accountId)
            var payload = result ?? ["status": "cancelled"]
            payload["account_id"] = accountId
            if payload["status"] as? String == "matched" {
                self.markApiCreditWebSyncPaired(accountId)
                self.lastSilentApiCreditBalanceSync[accountId] = Date()
                self.store.refresh(forceBackend: false)
            }
            // Strip large nested snapshots before injecting callback payload into WebView JS
            payload.removeValue(forKey: "dashboard")
            payload.removeValue(forKey: "status_snapshot")
            if let data = try? JSONSerialization.data(withJSONObject: payload),
               let jsonStr = String(data: data, encoding: .utf8) {
                let js = "typeof window.__nocapOnApiCreditBalanceSynced === 'function' && window.__nocapOnApiCreditBalanceSynced(\(jsonStr));"
                self.webView?.evaluateJavaScript(js, completionHandler: nil)
            }
        }
        controller.start()
    }

    private func maybeRunSilentApiCreditBalanceSync() {
        guard let dash = store.dashboard else { return }
        let now = Date()
        for acc in dash.accounts where acc.enabled && isApiCreditWebSyncPaired(acc.id) {
            guard activeApiCreditBalanceSyncs[acc.id] == nil else { continue }
            if let last = lastSilentApiCreditBalanceSync[acc.id], now.timeIntervalSince(last) < 25 * 60 { continue }
            lastSilentApiCreditBalanceSync[acc.id] = now
            startApiCreditBalanceSync(accountId: acc.id, provider: acc.provider, email: acc.email, interactive: false)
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
                content.title = nativeDisplayText(item.title)
                content.body = nativeDisplayText(item.body)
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
            } else if let threadID = Self.threadID(fromAction: action) {
                // "🔐 승인 필요" / "✅ 작업 완료" for a nocap chat: raise the window and jump to that thread.
                self.openThreadInWindow(threadID)
                completionHandler()
            } else if action == "open_sessions" || actionId == "OPEN_IN_NOCAP" {
                self.enqueueWebAction(.sessions)
                completionHandler()
            } else {
                self.openDashboardWindow()
                completionHandler()
            }
        }
    }

    /// Extracts the id from an `open_thread:<id>` notification action. Anything that is not a plain
    /// identifier is rejected, so the caller falls back to just opening the dashboard.
    private static func threadID(fromAction action: String) -> String? {
        let prefix = "open_thread:"
        guard action.hasPrefix(prefix) else { return nil }
        let raw = action.dropFirst(prefix.count).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty, raw.count <= 128 else { return nil }
        let allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_.:")
        guard raw.unicodeScalars.allSatisfy({ allowed.contains($0) }) else { return nil }
        return raw
    }

    private func enqueueWebAction(_ action: PendingWebAction) {
        pendingActions.append(action)
        openDashboardWindow()
        runWebHook()
    }

    private func runWebHook() {
        guard let wv = webView, !wv.isLoading, let url = wv.url,
              WebNavigationDelegate.isLocalNocapURL(url), let action = pendingActions.beginDelivery() else { return }
        wv.evaluateJavaScript(action.script) { [weak self] result, _ in
            guard let self = self else { return }
            if (result as? Bool) == true {
                self.pendingActions.finishDelivery(handled: true)
                self.runWebHook()
            } else {
                // The document may have finished before the frontend installs its hooks.
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
                    self.pendingActions.finishDelivery(handled: false)
                    self.runWebHook()
                }
            }
        }
    }

    private func openThreadInWindow(_ threadID: String) {
        enqueueWebAction(.openThread(threadID))
    }

    private func openPairingInWindow() {
        enqueueWebAction(.pairing)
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
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        updateSleepAssertion(keepAwake: false)
        webDelegate.voiceBridge.stopAll()
        webView?.configuration.userContentController.removeScriptMessageHandler(forName: "nocapVoice")
        webView?.configuration.userContentController.removeScriptMessageHandler(forName: "nocapSync")
        webView?.configuration.userContentController.removeScriptMessageHandler(forName: "nocapGoogleBilling")
        webView?.configuration.userContentController.removeScriptMessageHandler(forName: "nocapClaudeBilling")
        webView?.configuration.userContentController.removeScriptMessageHandler(forName: "nocapApiCreditBalance")
        for controller in activeClaudeBillingSyncs.values {
            controller.onFinished = nil
            controller.cancel()
        }
        activeClaudeBillingSyncs.removeAll()
        for controller in activeApiCreditBalanceSyncs.values {
            controller.onFinished = nil
            controller.cancel()
        }
        activeApiCreditBalanceSyncs.removeAll()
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

        // View menu (Cmd+R reload, zoom, full screen, Cmd+N new chat)
        let viewItem = NSMenuItem()
        let viewMenu = NSMenu(title: "View")
        viewMenu.addItem(withTitle: "New Chat", action: #selector(newChatFromMenu), keyEquivalent: "n")
        viewMenu.addItem(NSMenuItem.separator())
        viewMenu.addItem(withTitle: "Reload", action: #selector(reloadWebView), keyEquivalent: "r")
        viewMenu.addItem(NSMenuItem.separator())
        viewMenu.addItem(withTitle: "Actual Size", action: #selector(zoomActualSize), keyEquivalent: "0")
        viewMenu.addItem(withTitle: "Zoom In", action: #selector(zoomIn), keyEquivalent: "+")
        // ⌘= (no Shift) also zooms in, like every browser.
        let zoomInUnshifted = viewMenu.addItem(withTitle: "Zoom In", action: #selector(zoomIn), keyEquivalent: "=")
        zoomInUnshifted.isHidden = true
        zoomInUnshifted.allowsKeyEquivalentWhenHidden = true
        viewMenu.addItem(withTitle: "Zoom Out", action: #selector(zoomOut), keyEquivalent: "-")
        viewMenu.addItem(NSMenuItem.separator())
        let fullScreen = viewMenu.addItem(
            withTitle: "Toggle Full Screen",
            action: #selector(NSWindow.toggleFullScreen(_:)),
            keyEquivalent: "f"
        )
        fullScreen.keyEquivalentModifierMask = [.control, .command]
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
        guard let wv = webView else {
            openDashboardWindow()
            return
        }
        // `reload()` is a no-op when nothing was ever committed (cold boot, dead content process).
        if wv.url.map(WebNavigationDelegate.isLocalNocapURL) != true {
            webDelegate.loadDashboard(in: wv)
        } else {
            wv.reload()
        }
    }

    @objc private func newChatFromMenu() {
        enqueueWebAction(.newChat)
    }

    private func setPageZoom(_ zoom: CGFloat) {
        guard let wv = webView else { return }
        let clamped = min(max(zoom, 0.5), 3.0)
        wv.pageZoom = clamped
        UserDefaults.standard.set(Double(clamped), forKey: Self.pageZoomDefaultsKey)
    }

    @objc private func zoomIn() {
        setPageZoom((webView?.pageZoom ?? 1.0) * 1.1)
    }

    @objc private func zoomOut() {
        setPageZoom((webView?.pageZoom ?? 1.0) / 1.1)
    }

    @objc private func zoomActualSize() {
        setPageZoom(1.0)
    }

    @objc private func openSettingsFromMenu() {
        openSettingsInWindow(tab: "general", checkUpdate: false)
    }

    @objc private func checkForUpdatesFromMenu() {
        openSettingsInWindow(tab: "general", checkUpdate: true)
    }

    private func openSettingsInWindow(tab: String, checkUpdate: Bool) {
        enqueueWebAction(.settings(tab, checkUpdate: checkUpdate))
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
                onOpenPairing: { [weak self] in
                    self?.popover.performClose(nil)
                    self?.openPairingInWindow()
                },
                onOpenThread: { [weak self] threadID in
                    self?.popover.performClose(nil)
                    self?.openThreadInWindow(threadID)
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
            store.refreshKeepAwakeSignals()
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
            if let wv = webView, wv.url.map(WebNavigationDelegate.isLocalNocapURL) != true, !wv.isLoading {
                webDelegate.loadDashboard(in: wv)
            }
            return
        }

        let config = WKWebViewConfiguration()
        let bridgeScript = WKUserScript(
            source: "window.__nocapNativeGoogleBilling = true; window.__nocapNativeClaudeBilling = true; window.__nocapNativeApiCreditBalance = true;",
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        )
        config.userContentController.addUserScript(bridgeScript)
        config.userContentController.addUserScript(WKUserScript(
            source: "window.__NOCAP_NATIVE_VOICE__ = true;", injectionTime: .atDocumentStart, forMainFrameOnly: true
        ))
        config.userContentController.add(webDelegate.voiceBridge, name: "nocapVoice")
        config.userContentController.add(webDelegate, name: "nocapSync")
        config.userContentController.add(webDelegate, name: "nocapGoogleBilling")
        config.userContentController.add(webDelegate, name: "nocapClaudeBilling")
        config.userContentController.add(webDelegate, name: "nocapApiCreditBalance")
        webDelegate.checkBackend = { [weak self] completion in
            guard let self = self else { completion(.down); return }
            self.backendQueue.async {
                let health = self.probeBackendHealth()
                DispatchQueue.main.async { completion(health) }
            }
        }
        webDelegate.onDashboardFinished = { [weak self] in self?.runWebHook() }
        webDelegate.onSyncRequested = { [weak self] in
            self?.store.refresh(forceBackend: false)
            self?.store.refreshKeepAwakeSignals()
            self?.drainPendingNotifications()
        }
        webDelegate.onClaudeBillingRequested = { [weak self] accountId, email, interactive, expectedOrgUuid in
            self?.startClaudeBillingSync(accountId: accountId, email: email, interactive: interactive, expectedOrgUuid: expectedOrgUuid)
        }
        webDelegate.onGoogleBillingRequested = { [weak self] accountId, email, interactive in
            self?.startGoogleBillingSync(accountId: accountId, email: email, interactive: interactive)
        }
        webDelegate.onApiCreditBalanceRequested = { [weak self] accountId, provider, email, interactive in
            self?.startApiCreditBalanceSync(accountId: accountId, provider: provider, email: email, interactive: interactive)
        }
        webDelegate.onBackendBroken = { [weak self] done in
            guard let self = self else { done(); return }
            self.backendQueue.async {
                // One 4xx page is not proof the server is broken: go through the hardened probe, which
                // only restarts a server that keeps failing, instead of killing it (and its turns) outright.
                self.ensureBackendRunningLocked()
                done()
            }
        }
        webDelegate.onBackendUnreachable = { [weak self] in
            guard let self = self, Date().timeIntervalSince(self.lastUnreachableRecovery) > 10 else { return }
            self.lastUnreachableRecovery = Date()
            self.backendQueue.async {
                self.ensureBackendRunningLocked()
            }
        }
        let wv = WKWebView(frame: .zero, configuration: config)
        wv.navigationDelegate = webDelegate
        wv.uiDelegate = webDelegate
        let savedZoom = UserDefaults.standard.double(forKey: Self.pageZoomDefaultsKey)
        if savedZoom >= 0.5, savedZoom <= 3.0 {
            wv.pageZoom = CGFloat(savedZoom)
        }
        webDelegate.loadDashboard(in: wv)
        webView = wv

        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1240, height: 820),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.minSize = NSSize(width: 780, height: 540)
        win.title = "nocap"
        win.collectionBehavior.insert(.fullScreenPrimary)
        // Restore the last size/position; only a first launch (nothing saved yet) centres the default frame.
        if !win.setFrameUsingName(Self.mainWindowAutosaveName) {
            win.center()
        }
        win.setFrameAutosaveName(Self.mainWindowAutosaveName)
        win.isReleasedWhenClosed = false
        win.delegate = self
        win.contentView = wv
        win.makeKeyAndOrderFront(nil)
        mainWindow = win
        NSApp.activate(ignoringOtherApps: true)
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        for controller in activeClaudeBillingSyncs.values {
            controller.cancel()
        }
        // Keep running in menu bar when window is closed
        webDelegate.voiceBridge.stopAll()
        sender.orderOut(nil)
        return false
    }

    private var bundleVersion: String? {
        let plist = Bundle.main.bundleURL.appendingPathComponent("Contents/Info.plist")
        return NSDictionary(contentsOf: plist)?["CFBundleShortVersionString"] as? String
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

    private func probeBackendHealth(timeout: TimeInterval = 0.6) -> BackendHealth {
        guard let healthURL = URL(string: "http://127.0.0.1:4747/api/health"),
              let rootURL = URL(string: "http://127.0.0.1:4747/") else {
            return .down
        }

        let lock = NSLock()
        let sem = DispatchSemaphore(value: 0)
        var healthStatus = 0
        var healthData: Data?
        var connectionRefused = false
        var req = URLRequest(url: healthURL, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        req.timeoutInterval = timeout
        let healthTask = URLSession.shared.dataTask(with: req) { data, resp, err in
            lock.lock()
            if let http = resp as? HTTPURLResponse {
                healthStatus = http.url == healthURL ? http.statusCode : -1
            }
            healthData = data
            if let nsErr = err as NSError?, nsErr.domain == NSURLErrorDomain, nsErr.code == NSURLErrorCannotConnectToHost {
                connectionRefused = true
            }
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
        let refusedSnapshot = connectionRefused
        lock.unlock()

        guard statusSnapshot == 200 else {
            // Only a refused connection proves nothing is listening. A timeout means a server may be alive
            // but busy; calling that "down" would spawn a second server that cannot bind the port.
            if statusSnapshot != 0 { return .portConflict }
            return refusedSnapshot ? .down : .stale(pid: nil)
        }

        guard let data = dataSnapshot, let status = NocapHealth.verified(data) else {
            return .portConflict
        }
        if status.ui_ok == false { return .stale(pid: status.pid) }
        if let expected = bundleVersion, !expected.isEmpty, status.version != expected {
            return .stale(pid: status.pid)
        }

        // Also verify GET / actually serves the UI HTML (not a 404 from an orphaned .app.bak cwd)
        let rootSem = DispatchSemaphore(value: 0)
        var rootOk = false
        var rootReq = URLRequest(url: rootURL, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        rootReq.timeoutInterval = timeout
        let rootTask = URLSession.shared.dataTask(with: rootReq) { data, resp, _ in
            lock.lock()
            if let http = resp as? HTTPURLResponse,
               http.url == rootURL, http.statusCode == 200,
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
        return rootOkSnapshot ? .ready : .stale(pid: status.pid)
    }

    private func terminateBundledServer(_ pid: pid_t) -> Bool {
        guard pid > 1, let resources = Bundle.main.resourceURL else { return false }
        let expected = resources.appendingPathComponent("nocap-server").resolvingSymlinksInPath()
        var path = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        let size = UInt32(path.count)
        guard proc_pidpath(pid, &path, size) > 0 else { return false }
        let actual = URL(fileURLWithPath: String(cString: path)).resolvingSymlinksInPath()
        guard actual.path == expected.path else { return false }
        return kill(pid, SIGTERM) == 0
    }

    private func stopStaleBackendsLocked() {
        guard let proc = backendProcess, proc.isRunning else { return }
        proc.terminate()
        for _ in 0..<15 {
            if !proc.isRunning { return }
            Thread.sleep(forTimeInterval: 0.1)
        }
        if proc.isRunning {
            kill(proc.processIdentifier, SIGKILL)
            proc.waitUntilExit()
        }
    }

    /// A first probe already failed. Keep probing, with a patient timeout, and report `.stale` only after
    /// 3 consecutive failures spread over at least 3 seconds. The first healthy answer wins, so a server
    /// that was merely slow keeps its live turns and its tunnel.
    private func confirmBackendStaleLocked() -> BackendHealth {
        let started = Date()
        var failures = 1
        while true {
            Thread.sleep(forTimeInterval: 1.5)
            let health = probeBackendHealth(timeout: 2.0)
            switch health {
            case .ready:
                return .ready
            case .portConflict:
                return .portConflict
            case .down:
                return .down
            case .stale:
                failures += 1
                if failures >= 3, Date().timeIntervalSince(started) >= 3.0 {
                    return health
                }
            }
        }
    }

    /// Must ONLY be called on `backendQueue` (serializes process spawn/stop cleanly).
    private func ensureBackendRunningLocked() {
        var health = probeBackendHealth(timeout: 0.5)
        if case .stale = health {
            health = confirmBackendStaleLocked()
        }
        switch health {
        case .ready, .portConflict:
            return
        case .stale(let pid):
            if backendProcess?.isRunning == true {
                stopStaleBackendsLocked()
            } else {
                guard let pid, terminateBundledServer(pid) else { return }
                for _ in 0..<30 {
                    if probeBackendHealth(timeout: 0.2) == .down { break }
                    Thread.sleep(forTimeInterval: 0.1)
                }
            }
            guard probeBackendHealth() == .down else { return }
        case .down:
            break
        }

        guard let resDir = Bundle.main.resourceURL else { return }
        let bin = resDir.appendingPathComponent("nocap-server")
        guard FileManager.default.isExecutableFile(atPath: bin.path) else { return }

        let proc = Process()
        proc.executableURL = bin
        proc.currentDirectoryURL = resDir
        proc.standardInput = FileHandle.nullDevice
        var env = ProcessInfo.processInfo.environment
        env["NOCAP_PARENT_PID"] = String(ProcessInfo.processInfo.processIdentifier)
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
        let previous = backendProcess
        do {
            try proc.run()
        } catch {
            return
        }
        backendProcess = proc

        // Wait briefly for 127.0.0.1:4747 to bind and serve / (usually <50ms) so WKWebView never hits 404/refused
        for _ in 0..<30 {
            if !proc.isRunning {
                // The child died straight away, which means another server already owns the port. Keep
                // tracking the process we had so quitting still stops the real one.
                if backendProcess === proc {
                    backendProcess = previous?.isRunning == true ? previous : nil
                }
                return
            }
            if probeBackendHealth(timeout: 0.2) == .ready {
                return
            }
            Thread.sleep(forTimeInterval: 0.1)
        }
    }
}

#if NOCAP_SHELL_TESTS
// Standalone synthetic fixtures. The regression build never starts NSApplication.
private func testNativeShell() throws {
    let valid = #"{"app":"nocap","ok":true,"pid":42}"#
    precondition(NocapHealth.verified(Data(valid.utf8))?.pid == 42)
    for invalid in ["<html></html>", "[]", #"{"ok":true}"#,
                    valid.replacingOccurrences(of: "nocap", with: "other"),
                    valid.replacingOccurrences(of: "true", with: "1"),
                    valid.replacingOccurrences(of: "true", with: "false"),
                    valid.replacingOccurrences(of: "42", with: "true"),
                    valid.replacingOccurrences(of: "42", with: #""42""#),
                    valid.replacingOccurrences(of: "42", with: "0")] {
        precondition(NocapHealth.verified(Data(invalid.utf8)) == nil)
    }

    let label = "Account alice+test@example.org"
    precondition(nativeDisplayText(label, maskEmails: true) == "Account a***@example.org")
    precondition(nativeDisplayText(label, maskEmails: false) == label)

    var activity = PollSequence()
    var remote = PollSequence()
    let idle = activity.next()
    let remoteID = remote.next()
    let active = activity.next()
    precondition(idle != activity.current && active == activity.current && remoteID == remote.current)

    var actions = WebActionQueue()
    actions.append(.openThread("fixture"))
    actions.append(.newChat)
    for _ in 0..<30 {
        guard case .openThread("fixture")? = actions.beginDelivery() else { preconditionFailure() }
        precondition(actions.beginDelivery() == nil)
        actions.finishDelivery(handled: false)
    }
    guard case .openThread("fixture")? = actions.beginDelivery() else { preconditionFailure() }
    actions.finishDelivery(handled: true)
    guard case .newChat? = actions.beginDelivery() else { preconditionFailure() }
    actions.finishDelivery(handled: true)
    precondition(actions.beginDelivery() == nil)

    let files = FileManager.default
    let dir = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try files.createDirectory(at: dir, withIntermediateDirectories: false)
    defer { try? files.removeItem(at: dir) }
    let url = dir.appendingPathComponent("export.md")
    let original = Data("original".utf8)
    let updated = Data("updated".utf8)
    let first = ExportDestination(url)
    try original.write(to: first.tempURL)
    try first.publish()
    let cancelled = ExportDestination(url)
    try updated.write(to: cancelled.tempURL)
    cancelled.discard()
    let preserved = try Data(contentsOf: url)
    precondition(preserved == original && !files.fileExists(atPath: cancelled.tempURL.path))
    let completed = ExportDestination(url)
    try updated.write(to: completed.tempURL)
    try completed.publish()
    let replaced = try Data(contentsOf: url)
    precondition(replaced == updated && !files.fileExists(atPath: completed.tempURL.path))
}
try testNativeShell()
#else
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = AppDelegate()
app.delegate = delegate
app.run()
#endif
