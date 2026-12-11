import AppKit
import ApplicationServices
@preconcurrency import AVFoundation
import CryptoKit
@preconcurrency import Speech
import SwiftUI
import UserNotifications
import WebKit

// MARK: - API Models & Helpers

struct TRNotificationSessionTarget: Decodable { let provider, session_id: String; let resume_id, cwd, bundle_id, deep_link_url, claude_profile_dir: String? }
struct TRPendingNotification: Decodable { let id, title, body, action: String; let session_target: TRNotificationSessionTarget? }
struct TRServiceStatus: Decodable, Identifiable { var id: String { name }; let provider, name, indicator, description, url: String }
struct TRAutoRedeemStatus: Decodable {
    let armed_count: Int; let keep_awake_active: Bool
    let next_credit_label, next_account_label, next_provider, next_expires_at, next_trigger_at, next_skip_reason: String?
    let next_usable_now, next_has_usage: Bool?
    let last_attempt_at, last_attempt_outcome, last_attempt_error: String?
}
struct TRDashboard: Decodable {
    let recommendations: [TRRec]; let accounts: [TRAccount]
    let menu_bar_mode: String?; let service_status: [TRServiceStatus]?
    let keep_awake_for_banked_redeem: Bool?; let auto_redeem_status: TRAutoRedeemStatus?
    let unread_notifications_count: Int?
}
struct TRRec: Decodable, Identifiable { var id: String { account_id }; let account_id, provider, label, tier_label, headline: String; let weekly_remaining: Double? }
struct TRBillingInfo: Decodable { let plan_name, renewal_source: String? }
struct TRTokenEstimate: Decodable { let tier_label: String; let weekly_capacity_tokens: UInt64; let remaining_weekly_tokens: UInt64? }
struct TRBanked: Decodable { let id: String }
struct TRSetupStatus: Decodable { let launch_at_login: Bool }
struct TRUpdateStatus: Decodable { let latest_version: String?; let update_available, updating: Bool }
struct TRRemoteDevice: Decodable { let device_id: String; let last_seen_at: String?; let connected: Bool? }
struct TRRemoteStatus: Decodable {
    let enabled, listening: Bool; let port: Int?
    let bind_address, tailscale_ip, tailscale_dns, tunnel_mode, last_error: String?
    let cloudflared_installed: Bool?; let devices: [TRRemoteDevice]?
}
struct TRThreadActivity: Decodable {
    let thread_id: String; let status, active_turn_id: String?; let pending_approval_count: Int?
    var isActive: Bool { !(active_turn_id ?? "").isEmpty || status == "running" || status == "stopping" || status == "needs_approval" }
}

struct TRWindow: Decodable {
    let id: String?; let label: String; let remaining_percent: Double?; let window_seconds: UInt64?; let resets_at: String?
    private static let scoped = ["spark", "fable", "overage_included", "sonnet", "opus", "oauth apps", "oauth_apps", "cowork"]
    var isScopedSecondaryWindow: Bool { let k = id?.lowercased() ?? "", n = label.lowercased(); return k.hasPrefix("claude-limit-") || Self.scoped.contains { k.contains($0) || n.contains($0) } }
    var isPrimary5hWindow: Bool { !isScopedSecondaryWindow && (id?.lowercased() == "five_hour" || (window_seconds.map { $0 <= 21_600 } ?? false) || label.lowercased().contains("5h") || label.lowercased().contains("session")) }
    var isProvider5hWindow: Bool { isPrimary5hWindow && id != "manual-session" }
    var hasWeeklyCadence: Bool { id?.lowercased() == "seven_day" || (window_seconds.map { $0 >= 86_400 } ?? false) || label.lowercased().contains("weekly") || label.lowercased().contains("7d") }
    var isAggregateWeeklyWindow: Bool { !isScopedSecondaryWindow && !isPrimary5hWindow && hasWeeklyCadence }
}

struct TRAccount: Decodable, Identifiable {
    let id, provider, label: String; let email, plan, session_5h_mode, external_account_id: String?
    let enabled: Bool; let is_active_local, has_credentials: Bool?; let earliest_banked_expiry_hours: Double?
    let billing: TRBillingInfo?; let token_estimate: TRTokenEstimate; let windows: [TRWindow]; let banked_resets: [TRBanked]

    var aggregateWeeklyWindow: TRWindow? { windows.first { $0.id?.lowercased() == "seven_day" && $0.isAggregateWeeklyWindow } ?? windows.first(where: \.isAggregateWeeklyWindow) }
    var isWeeklyOnly: Bool {
        if let mode = session_5h_mode { return mode == "weekly_only" }
        if windows.contains(where: \.isProvider5hWindow) { return false }
        if provider == "claude" { return [plan, billing?.plan_name, token_estimate.tier_label].contains { $0?.lowercased().contains("ultra") == true } }
        return provider == "codex" && aggregateWeeklyWindow != nil
    }
    var sessionWindow: TRWindow? { isWeeklyOnly ? nil : (windows.first(where: \.isProvider5hWindow) ?? windows.first(where: \.isPrimary5hWindow)) }
}

private struct NocapHealth: Decodable {
    let app: String; let ok: Bool; let pid: Int32; let version: String?; let ui_ok: Bool?
    static func verified(_ data: Data) -> Self? {
        guard let s = try? JSONDecoder().decode(Self.self, from: data), s.app == "nocap", s.ok, s.pid > 0 else { return nil }
        return s
    }
}

enum NocapEndpoint {
    static let base = URL(string: "http://127.0.0.1:4747/")!, port = 4747
    private static let pathAllowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-._~"))
    static func api(_ path: String) -> URL { URL(string: "http://127.0.0.1:4747/api/\(path)") ?? base }
    static func pathSegment(_ v: String) -> String? { v.addingPercentEncoding(withAllowedCharacters: pathAllowed) }
    static func matches(_ responseURL: URL?, requested: URL) -> Bool {
        guard let r = responseURL else { return false }
        let normPath: (URL) -> String = { $0.path.isEmpty ? "/" : $0.path }
        return r.scheme?.lowercased() == requested.scheme?.lowercased()
            && r.host?.lowercased() == requested.host?.lowercased()
            && r.port == requested.port
            && normPath(r) == normPath(requested)
            && r.query == requested.query
    }
    static func isLocalURL(_ url: URL) -> Bool {
        let h = url.host?.lowercased() ?? ""
        return url.scheme?.lowercased() == "http" && (h == "127.0.0.1" || h == "localhost") && url.port == port
    }
    static func isLocalOrigin(_ o: WKSecurityOrigin) -> Bool {
        o.`protocol` == "http" && (o.host == "127.0.0.1" || o.host == "localhost") && o.port == port
    }
    static func jsonRequest(_ path: String, method: String = "POST", body: [String: Any]? = nil, timeout: TimeInterval = 10) -> URLRequest? {
        var req = URLRequest(url: api(path), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        req.httpMethod = method
        if let body {
            guard let data = try? JSONSerialization.data(withJSONObject: body) else { return nil }
            req.setValue("application/json", forHTTPHeaderField: "Content-Type"); req.httpBody = data
        }
        return req
    }
}

private enum NocapPalette {
    static let red = Color(red: 0.86, green: 0.15, blue: 0.15), amber = Color(red: 0.85, green: 0.47, blue: 0.02)
    static let green = Color(red: 0.09, green: 0.64, blue: 0.29), blue = Color(red: 0.15, green: 0.39, blue: 0.92), emerald = Color(red: 0.06, green: 0.73, blue: 0.51)
}

private let isoFractionalFmt: ISO8601DateFormatter = { let f = ISO8601DateFormatter(); f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]; return f }()
private let isoStandardFmt: ISO8601DateFormatter = { let f = ISO8601DateFormatter(); f.formatOptions = [.withInternetDateTime]; return f }()
private let emailMaskRegex = try! NSRegularExpression(pattern: #"([\w.!#$%&'*+/=?^_`{|}~-])[\w.!#$%&'*+/=?^_`{|}~-]*@([\w-]+(?:\.[\w-]+)*)"#)

extension Double { func clamped(to r: ClosedRange<Double>) -> Double { min(max(self, r.lowerBound), r.upperBound) } }

func parseISO8601Date(_ raw: String?) -> Date? { raw.flatMap { isoFractionalFmt.date(from: $0) ?? isoStandardFmt.date(from: $0) } }

private func nativeDisplayText(_ text: String, maskEmails: Bool = UserDefaults.standard.object(forKey: "nocap-privacy") as? Bool ?? true) -> String {
    guard maskEmails, text.contains("@") else { return text }
    return emailMaskRegex.stringByReplacingMatches(in: text, range: NSRange(text.startIndex..., in: text), withTemplate: "$1***@$2")
}

func providerShortCode(_ p: String) -> String { p == "codex" ? "C" : p == "claude" ? "L" : p == "antigravity" ? "A" : "" }

func formatShortDurationHours(_ hrs: Double, omitZeroHours: Bool = true) -> String {
    if hrs >= 24 { return "\(Int(hrs / 24))d\(Int(hrs.truncatingRemainder(dividingBy: 24)))h" }
    let h = Int(hrs), m = Int((hrs - Double(h)) * 60)
    return (omitZeroHours && h == 0) ? "\(max(1, m))m" : "\(h)h\(m)m"
}

func sessionWindowBadge(_ acc: TRAccount) -> (pct: Int, resetText: String?)? {
    guard let win = acc.sessionWindow, let rem = win.remaining_percent else { return nil }
    let hrs = parseISO8601Date(win.resets_at).map { $0.timeIntervalSinceNow / 3600.0 }
    return (Int(rem.rounded().clamped(to: 0...100)), hrs.flatMap { $0 > 0 ? formatShortDurationHours($0) : nil })
}

func weeklyResetBadge(_ acc: TRAccount) -> String? {
    guard let dt = parseISO8601Date(acc.aggregateWeeklyWindow?.resets_at) else { return nil }
    let hrs = dt.timeIntervalSinceNow / 3600.0
    return hrs > 0 ? formatShortDurationHours(hrs) : nil
}

func primaryWindowPercent(_ acc: TRAccount) -> Double? {
    if let weekly = acc.aggregateWeeklyWindow { return weekly.remaining_percent }
    guard !acc.isWeeklyOnly else { return nil }
    return (acc.sessionWindow ?? acc.windows.first { !$0.isScopedSecondaryWindow })?.remaining_percent
}

func computeOverallRemainingPercent(_ dash: TRDashboard) -> Int? {
    var totalRem = 0.0, totalCap = 0.0
    for acc in dash.accounts where acc.enabled {
        if let rem = acc.token_estimate.remaining_weekly_tokens, acc.token_estimate.weekly_capacity_tokens > 0 {
            totalRem += Double(rem); totalCap += Double(acc.token_estimate.weekly_capacity_tokens)
        }
    }
    if totalCap > 0 { return Int(((totalRem / totalCap) * 100.0).rounded().clamped(to: 0...100)) }
    let pcts = dash.accounts.filter(\.enabled).compactMap(primaryWindowPercent)
    return pcts.isEmpty ? nil : Int((pcts.reduce(0, +) / Double(pcts.count)).rounded().clamped(to: 0...100))
}

func formatMenuBarTitle(_ dash: TRDashboard) -> String {
    let prefix = (dash.service_status ?? []).contains { $0.indicator != "none" && $0.indicator != "unknown" } ? "⚠ " : ""
    switch dash.menu_bar_mode ?? "overall" {
    case "providers":
        let parts: [String] = [("codex", "C"), ("claude", "L"), ("antigravity", "A")].compactMap { prov, short in
            let pcts = dash.accounts.filter { $0.enabled && $0.provider == prov }.compactMap(primaryWindowPercent)
            return pcts.isEmpty ? nil : "\(short)\(Int((pcts.reduce(0, +) / Double(pcts.count)).rounded().clamped(to: 0...100)))"
        }
        if !parts.isEmpty { return prefix + parts.joined(separator: " ") }
    case "cook_first":
        if let top = dash.recommendations.first,
           let pct = top.weekly_remaining ?? dash.accounts.first(where: { $0.id == top.account_id }).flatMap(primaryWindowPercent) {
            return "\(prefix)#1 \(Int(pct.rounded()))%"
        }
    case "urgent_reset":
        let now = Date()
        enum P: Int { case usableWeekly, weeklyRecovery, session, scopedWeekly }
        var best: (P, Double, String)?
        func take(_ p: P, _ h: Double, _ tag: String) { if best.map({ ($0.0.rawValue, $0.1) > (p.rawValue, h) }) ?? true { best = (p, h, tag) } }
        for acc in dash.accounts where acc.enabled {
            let tag = providerShortCode(acc.provider), wkOnly = acc.isWeeklyOnly
            for win in acc.windows {
                guard let dt = parseISO8601Date(win.resets_at) else { continue }
                let h = dt.timeIntervalSince(now) / 3600; guard h > 0 else { continue }
                if win.isAggregateWeeklyWindow { take((win.remaining_percent ?? 100) > 5 ? .usableWeekly : .weeklyRecovery, h, tag) }
                else if !wkOnly && win.isPrimary5hWindow { take(.session, h, tag) }
                else if win.isScopedSecondaryWindow && win.hasWeeklyCadence { take(.scopedWeekly, h, "\(tag) scoped · \(win.label)") }
            }
            if let bankedH = acc.earliest_banked_expiry_hours, bankedH > 0 { take(.usableWeekly, bankedH, tag) }
        }
        if let b = best { return "\(prefix)\(b.2.isEmpty ? "" : "\(b.2) ")\(formatShortDurationHours(b.1, omitZeroHours: false))" }
    default: break
    }
    return computeOverallRemainingPercent(dash).map { "\(prefix)\($0)%" } ?? "\(prefix)--%"
}

func quotaBarColor(_ pct: Double?) -> Color {
    guard let p = pct else { return .secondary }
    return p <= 15 ? NocapPalette.red : p <= 35 ? NocapPalette.amber : NocapPalette.green
}

func providerColor(_ p: String) -> Color {
    p == "antigravity" ? NocapPalette.blue : p == "codex" ? NocapPalette.emerald : p == "claude" ? NocapPalette.amber : .gray
}

func remoteStatusSummary(_ status: TRRemoteStatus?, now: Date = Date()) -> String {
    guard let s = status else { return "Checking…" }
    guard s.enabled else { return "Off" }
    let mode: String = switch s.tunnel_mode ?? "none" {
    case "cloudflare": "Cloudflare"
    case "tailscale_serve": "Tailscale"
    default: (s.tailscale_ip.map { !$0.isEmpty && s.bind_address == $0 } ?? false) ? "Tailscale" : "Direct"
    }
    guard s.listening else { return "\(mode) · starting…" }
    let devs = s.devices ?? []
    var parts = [mode, devs.count == 1 ? "1 device" : "\(devs.count) devices"]
    let active = devs.filter { $0.connected ?? parseISO8601Date($0.last_seen_at).map { now.timeIntervalSince($0) < 120 } ?? false }.count
    if active > 0 { parts.append("\(active) active") }
    return parts.joined(separator: " · ")
}

private struct PollSequence {
    private(set) var current: UInt64 = 0
    mutating func next() -> UInt64 { current &+= 1; return current }
}

private final class ConditionalFetchCache {
    enum Outcome<T> { case unchanged, updated(T), failed(Error?) }
    private let lock = NSLock()
    private var etags: [String: String] = [:]
    private var hashes: [String: SHA256.Digest] = [:]

    func applyHeaders(for key: String, to req: inout URLRequest) {
        lock.lock(); let etag = etags[key]; lock.unlock()
        if let etag { req.setValue(etag, forHTTPHeaderField: "If-None-Match") }
    }

    func process<T: Decodable>(_ type: T.Type, key: String, data: Data?, response: URLResponse?, error: Error?) -> Outcome<T> {
        if let error { return .failed(error) }
        guard let http = response as? HTTPURLResponse else { return .failed(nil) }
        if http.statusCode == 304 { return .unchanged }
        guard http.statusCode == 200, let data else { return .failed(nil) }
        let digest = SHA256.hash(data: data), newEtag = http.value(forHTTPHeaderField: "ETag")
        lock.lock()
        let same = (hashes[key] == digest)
        if let newEtag { etags[key] = newEtag }
        lock.unlock()
        if same { return .unchanged }
        do {
            let decoded = try JSONDecoder().decode(T.self, from: data)
            lock.lock(); hashes[key] = digest; lock.unlock()
            return .updated(decoded)
        } catch { return .failed(error) }
    }

    func invalidate(_ key: String) { lock.lock(); etags.removeValue(forKey: key); hashes.removeValue(forKey: key); lock.unlock() }
}

func autoRedeemPopoverCopy(_ dash: TRDashboard, now: Date = Date(),
                           maskEmails: Bool = UserDefaults.standard.object(forKey: "nocap-privacy") as? Bool ?? true) -> (title: String, detail: String, keepAwake: Bool)? {
    let ar = dash.auto_redeem_status
    let armed = ar?.armed_count ?? 0, keepAwake = (ar?.keep_awake_active ?? false) || (dash.keep_awake_for_banked_redeem ?? false)
    guard armed > 0 || keepAwake else { return nil }
    var parts = [armed > 0 ? "Auto-redeem armed ×\(armed)" : "Auto-redeem active"]
    if let dt = parseISO8601Date(ar?.next_trigger_at) {
        let hrs = dt.timeIntervalSince(now) / 3600.0
        parts.append(hrs > 0 ? "in \(formatShortDurationHours(hrs))" : "due now")
    }
    if let acct = ar?.next_account_label, !acct.isEmpty { parts.append(nativeDisplayText(acct, maskEmails: maskEmails)) }
    var detail = keepAwake
        ? "Keeping Mac awake — lid-close or sleep cancels auto-redeem."
        : "Keep Mac awake before expiry — lid-close or sleep cancels auto-redeem."
    if let note = [ar?.next_skip_reason, ar?.last_attempt_error].compactMap({ $0 }).first(where: { !$0.isEmpty }) {
        detail += " (\(note))"
    }
    return (parts.joined(separator: " · "), detail, keepAwake)
}

func resolvedPollCadence(isSystemAsleep: Bool, isScreenAsleep: Bool, isSessionLocked: Bool,
                         isUIVisible: Bool, isKeepAwakeNeeded: Bool, keepAwakeForBankedRedeem: Bool,
                         hasArmedBankedRedeem: Bool = false) -> RadarStore.PollCadence {
    if isSystemAsleep { return .paused }
    if isScreenAsleep || isSessionLocked {
        return keepAwakeForBankedRedeem ? .background : ((isKeepAwakeNeeded || hasArmedBankedRedeem) ? .idleKeepAwake : .paused)
    }
    return isUIVisible ? .active : .background
}

// MARK: - Store

final class RadarStore: ObservableObject {
    enum PollCadence: Equatable {
        case active, background, idleKeepAwake, paused
        var interval: TimeInterval? { self == .active ? 30 : self == .background ? 60 : self == .idleKeepAwake ? 120 : nil }
    }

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
    var onConnectionLost, onRemoteNeedsPairing: (() -> Void)?
    var onKeepAwakeChange: ((Bool) -> Void)?
    var onUpdatingChange: ((Bool) -> Void)?

    private let cache = ConditionalFetchCache(), failureLimit = 4
    private var timer: Timer?, cadence: PollCadence = .paused, lastPollDate = Date.distantPast
    private var latestRequestID: UInt64 = 0, remoteSeq = PollSequence(), activitySeq = PollSequence()
    private var inFlightRegular = false, inFlightForce = false, pendingRegular = false
    private var hasActiveTurn = false, keepAwakeForBankedRedeem = false, hasArmedBankedRedeem = false
    private var lastKeepAwake: Bool?, lastBankedKeepAwake: Bool?, lastArmedBankedRedeem: Bool?
    private var remoteFailures = 0, activityFailures = 0, dashboardFailures = 0

    var isKeepAwakeForBankedRedeem: Bool { keepAwakeForBankedRedeem }
    var isArmedBankedRedeem: Bool { hasArmedBankedRedeem }
    var isKeepAwakeNeeded: Bool { (remote?.enabled ?? false) || hasActiveTurn || keepAwakeForBankedRedeem }
    func startPolling(cadence: PollCadence = .active) { setPollingCadence(cadence, immediateIfStale: true); fetchSetupStatus(); fetchUpdateStatus() }
    func stopPolling() { timer?.invalidate(); timer = nil; cadence = .paused }
    private func pollTick() { lastPollDate = Date(); refresh(forceBackend: false); refreshKeepAwakeSignals() }
    func refreshKeepAwakeSignals() { fetchRemoteStatus(); fetchThreadActivity() }
    private func publishKeepAwake() {
        let n = isKeepAwakeNeeded
        if lastKeepAwake != n || lastBankedKeepAwake != keepAwakeForBankedRedeem || lastArmedBankedRedeem != hasArmedBankedRedeem {
            lastKeepAwake = n; lastBankedKeepAwake = keepAwakeForBankedRedeem; lastArmedBankedRedeem = hasArmedBankedRedeem
            onKeepAwakeChange?(n)
        }
    }

    func setPollingCadence(_ next: PollCadence, immediateIfStale: Bool = false) {
        let interval = next.interval
        if cadence != next || (interval != nil && timer == nil) {
            cadence = next; timer?.invalidate(); timer = nil
            if let interval {
                let t = Timer.scheduledTimer(withTimeInterval: interval, repeats: true) { [weak self] _ in self?.pollTick() }
                t.tolerance = interval * 0.2; timer = t
            }
        }
        if immediateIfStale, let interval, Date().timeIntervalSince(lastPollDate) >= min(interval, 15) { pollTick() }
    }

    private func cachedGet<T: Decodable>(_ path: String, key: String, timeout: TimeInterval = 8,
                                         onOutcome: @escaping (ConditionalFetchCache.Outcome<T>) -> Void) {
        var req = URLRequest(url: NocapEndpoint.api(path), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        cache.applyHeaders(for: key, to: &req)
        URLSession.shared.dataTask(with: req) { [weak self] data, resp, err in
            guard let self else { return }
            let out = self.cache.process(T.self, key: key, data: data, response: resp, error: err)
            DispatchQueue.main.async { onOutcome(out) }
        }.resume()
    }

    private func sendJSON(_ path: String, method: String = "POST", body: [String: Any]? = nil, timeout: TimeInterval = 10,
                          done: ((Data?, HTTPURLResponse?, Error?) -> Void)? = nil) {
        guard let req = NocapEndpoint.jsonRequest(path, method: method, body: body, timeout: timeout) else { return }
        URLSession.shared.dataTask(with: req) { data, resp, err in
            DispatchQueue.main.async { done?(data, resp as? HTTPURLResponse, err) }
        }.resume()
    }

    func fetchRemoteStatus() {
        let reqID = remoteSeq.next()
        cachedGet("remote/status", key: "remote") { [weak self] (out: ConditionalFetchCache.Outcome<TRRemoteStatus>) in
            guard let self, reqID == self.remoteSeq.current else { return }
            switch out {
            case .unchanged: self.remoteFailures = 0
            case .updated(let d):
                self.remoteFailures = 0; self.remote = d
                if d.enabled && d.listening && self.remoteError != nil { self.remoteError = nil }
                self.publishKeepAwake()
            case .failed:
                self.remoteFailures += 1
                if self.remoteFailures >= self.failureLimit {
                    self.cache.invalidate("remote"); if self.remote != nil { self.remote = nil }; self.publishKeepAwake()
                }
            }
        }
    }

    func fetchThreadActivity() {
        let reqID = activitySeq.next()
        cachedGet("harness/threads", key: "threads") { [weak self] (out: ConditionalFetchCache.Outcome<[TRThreadActivity]>) in
            guard let self, reqID == self.activitySeq.current else { return }
            switch out {
            case .unchanged: self.activityFailures = 0
            case .updated(let threads):
                self.activityFailures = 0; self.hasActiveTurn = threads.contains(where: \.isActive)
                let waiting = threads.filter { ($0.pending_approval_count ?? 0) > 0 }
                let count = waiting.reduce(0) { $0 + ($1.pending_approval_count ?? 0) }, tid = waiting.first?.thread_id
                if self.pendingApprovalCount != count { self.pendingApprovalCount = count }
                if self.pendingApprovalThreadID != tid { self.pendingApprovalThreadID = tid }
                self.publishKeepAwake()
            case .failed:
                self.activityFailures += 1
                if self.activityFailures >= self.failureLimit {
                    self.cache.invalidate("threads"); self.hasActiveTurn = false
                    if self.pendingApprovalCount != 0 { self.pendingApprovalCount = 0 }
                    if self.pendingApprovalThreadID != nil { self.pendingApprovalThreadID = nil }
                    self.publishKeepAwake()
                }
            }
        }
    }

    func setRemoteEnabled(_ enabled: Bool) {
        guard !remoteBusy else { return }
        var body: [String: Any]?
        if enabled {
            let tunnel: String
            if let dns = remote?.tailscale_dns, !dns.isEmpty { tunnel = "tailscale_serve" }
            else if remote?.cloudflared_installed == true { tunnel = "cloudflare" }
            else { onRemoteNeedsPairing?(); return }
            var b: [String: Any] = ["bind_addr": "127.0.0.1", "tunnel": tunnel]
            if let port = remote?.port, port > 0 { b["port"] = port }
            body = b
        }
        remoteBusy = true; remoteError = nil
        sendJSON(enabled ? "remote/enable" : "remote/disable", body: body, timeout: 60) { [weak self] data, http, err in
            guard let self else { return }
            let ok = http.map { (200...299).contains($0.statusCode) } ?? false
            self.remoteBusy = false
            self.remoteError = ok ? nil : (
                data.flatMap { (try? JSONSerialization.jsonObject(with: $0) as? [String: Any])?["error"] as? String }.flatMap { $0.isEmpty ? nil : $0 }
                ?? err?.localizedDescription ?? "Remote access could not be changed"
            )
            if ok, let decoded = data.flatMap({ try? JSONDecoder().decode(TRRemoteStatus.self, from: $0) }) {
                self.remoteFailures = 0; self.cache.invalidate("remote"); self.remote = decoded; self.publishKeepAwake()
            }
            self.fetchRemoteStatus()
        }
    }

    func fetchUpdateStatus() {
        cachedGet("update/status", key: "update") { [weak self] (out: ConditionalFetchCache.Outcome<TRUpdateStatus>) in
            guard let self, case .updated(let d) = out else { return }
            if self.updateAvailable != d.update_available { self.updateAvailable = d.update_available }
            if self.latestVersion != d.latest_version { self.latestVersion = d.latest_version }
            if self.isUpdating != d.updating { self.isUpdating = d.updating; self.onUpdatingChange?(d.updating) }
        }
    }

    func applyUpdate() {
        if !isUpdating { isUpdating = true; onUpdatingChange?(true) }
        sendJSON("update/apply") { [weak self] _, _, _ in
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.0) { self?.cache.invalidate("update"); self?.fetchUpdateStatus() }
        }
    }

    func fetchSetupStatus() {
        cachedGet("setup/status", key: "setup") { [weak self] (out: ConditionalFetchCache.Outcome<TRSetupStatus>) in
            guard let self, case .updated(let d) = out, self.launchAtLogin != d.launch_at_login else { return }
            self.launchAtLogin = d.launch_at_login
        }
    }

    func toggleLaunchAtLogin() {
        let next = !launchAtLogin
        sendJSON("setup/autostart", body: ["enabled": next]) { [weak self] _, http, _ in
            if http.map({ (200...299).contains($0.statusCode) }) == true { self?.cache.invalidate("setup"); self?.launchAtLogin = next }
        }
    }

    func activateCodexAccount(id: String) {
        if let enc = NocapEndpoint.pathSegment(id) { sendJSON("accounts/\(enc)/activate-codex") { [weak self] _, _, _ in self?.refresh(forceBackend: false) } }
    }

    func setMenuBarMode(_ mode: String) {
        sendJSON("prefs", method: "PATCH", body: ["menu_bar_mode": mode]) { [weak self] _, _, _ in self?.refresh(forceBackend: false) }
    }

    func refresh(forceBackend: Bool) {
        if !forceBackend {
            if inFlightForce { return }
            if inFlightRegular { pendingRegular = true; return }
            inFlightRegular = true
        } else {
            inFlightForce = true; cache.invalidate("dashboard")
        }
        latestRequestID &+= 1
        let reqID = latestRequestID
        if (forceBackend || dashboard == nil), !loading { loading = true }

        var req = URLRequest(url: NocapEndpoint.api(forceBackend ? "refresh" : "dashboard"),
                             cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: forceBackend ? 60 : 12)
        req.httpMethod = forceBackend ? "POST" : "GET"
        if !forceBackend { cache.applyHeaders(for: "dashboard", to: &req) }

        URLSession.shared.dataTask(with: req) { [weak self] data, resp, err in
            guard let self else { return }
            let out = self.cache.process(TRDashboard.self, key: "dashboard", data: data, response: resp, error: err)
            DispatchQueue.main.async {
                if forceBackend { self.inFlightForce = false } else { self.inFlightRegular = false }
                let followUp = self.pendingRegular && !self.inFlightForce
                if followUp { self.pendingRegular = false }
                if reqID == self.latestRequestID {
                    if self.loading { self.loading = false }
                    switch out {
                    case .unchanged:
                        self.dashboardFailures = 0
                        if self.errorText != nil { self.errorText = nil }
                        if let dash = self.dashboard, dash.menu_bar_mode == "urgent_reset" { self.onStatusChange?(formatMenuBarTitle(dash)) }
                    case .updated(let decoded):
                        self.dashboard = decoded; self.dashboardFailures = 0
                        if self.errorText != nil { self.errorText = nil }
                        self.keepAwakeForBankedRedeem = (decoded.keep_awake_for_banked_redeem ?? false) || (decoded.auto_redeem_status?.keep_awake_active ?? false)
                        self.hasArmedBankedRedeem = (decoded.auto_redeem_status?.armed_count ?? 0) > 0
                        self.publishKeepAwake()
                        self.onStatusChange?(formatMenuBarTitle(decoded))
                    case .failed(let error):
                        self.dashboardFailures += 1
                        if self.dashboardFailures >= self.failureLimit {
                            self.keepAwakeForBankedRedeem = false; self.hasArmedBankedRedeem = false; self.publishKeepAwake()
                        }
                        if let nsErr = err as NSError? {
                            self.errorText = error?.localizedDescription ?? nsErr.localizedDescription
                            if !forceBackend || nsErr.code != NSURLErrorTimedOut { self.onStatusChange?("--%"); self.onConnectionLost?() }
                        } else { self.errorText = "Parse error" }
                    }
                }
                if followUp { self.refresh(forceBackend: false) }
            }
        }.resume()
    }
}

// MARK: - Popover SwiftUI View

private struct NocapLogoBadge: View {
    var size: CGFloat = 18
    private static let icon = Bundle.main.image(forResource: NSImage.Name("AppIcon")) ?? NSApp.applicationIconImage
    var body: some View {
        if let img = Self.icon {
            Image(nsImage: img).resizable().interpolation(.high).aspectRatio(contentMode: .fit).frame(width: size, height: size)
        } else {
            RoundedRectangle(cornerRadius: size * 0.24).fill(Color(red: 0.16, green: 0.16, blue: 0.17)).frame(width: size, height: size)
        }
    }
}

private struct AccountPopoverRow: View {
    let acc: TRAccount
    let onSwitchCodex, onTap: () -> Void
    var body: some View {
        let pct = primaryWindowPercent(acc), sess = sessionWindowBadge(acc), wkReset = weeklyResetBadge(acc)
        VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 8) {
                Circle().fill(providerColor(acc.provider)).frame(width: 6, height: 6)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 5) {
                        Text(nativeDisplayText(acc.label)).font(.system(size: 12, weight: .medium)).lineLimit(1)
                        if acc.provider == "claude" && acc.isWeeklyOnly {
                            Text("No 5h").font(.system(size: 9, weight: .medium)).foregroundColor(.secondary)
                                .padding(.horizontal, 4).background(Color.secondary.opacity(0.12), in: Capsule())
                                .fixedSize().help("No 5h limit · Weekly cap only")
                        }
                        if acc.provider == "codex" && acc.is_active_local == true {
                            Text("ACTIVE").font(.system(size: 8.5, weight: .bold, design: .monospaced))
                                .padding(.horizontal, 4).padding(.vertical, 1)
                                .background(NocapPalette.green.opacity(0.16)).foregroundColor(NocapPalette.green).cornerRadius(3)
                        }
                    }
                    HStack(spacing: 6) {
                        Text(acc.token_estimate.tier_label).font(.system(size: 10, design: .monospaced)).foregroundColor(.secondary).lineLimit(1)
                        if let s = sess {
                            Text("5h \(s.pct)%\(s.resetText.map { " · \($0)" } ?? "")")
                                .font(.system(size: 9.5, weight: s.pct <= 20 ? .bold : .medium, design: .monospaced))
                                .foregroundColor(s.pct <= 15 ? NocapPalette.red : s.pct <= 35 ? NocapPalette.amber : .secondary).lineLimit(1)
                        } else if let wk = wkReset {
                            Text("Wk \(wk)").font(.system(size: 9.5, design: .monospaced)).foregroundColor(.secondary).lineLimit(1)
                        }
                    }
                }
                Spacer()
                if acc.provider == "codex" && acc.is_active_local != true && acc.has_credentials == true {
                    Button("CLI Switch", action: onSwitchCodex).font(.system(size: 9.5, weight: .semibold)).buttonStyle(.bordered).controlSize(.mini)
                        .help("Switch ~/.codex/auth.json for Codex CLI (restart Codex App to reload; separate from ChatGPT.app login)")
                }
                VStack(alignment: .trailing, spacing: 1) {
                    Text(pct.map { "\(Int($0.rounded()))%" } ?? "—").font(.system(size: 12, weight: .bold, design: .monospaced))
                    if !acc.banked_resets.isEmpty { Text("+\(acc.banked_resets.count) BR").font(.system(size: 10, design: .monospaced)).foregroundColor(.secondary) }
                }
            }
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    RoundedRectangle(cornerRadius: 2).fill(Color.primary.opacity(0.08))
                    RoundedRectangle(cornerRadius: 2).fill(quotaBarColor(pct)).frame(width: geo.size.width * CGFloat((pct ?? 0).clamped(to: 0...100) / 100.0))
                }
            }.frame(height: 4)
        }.padding(.horizontal, 14).padding(.vertical, 8).contentShape(Rectangle()).onTapGesture(perform: onTap)
    }
}

struct MenuBarPopoverView: View {
    @ObservedObject var store: RadarStore
    let onOpenWindow, onOpenNotifications, onOpenSettings, onOpenBrowser, onOpenPairing, onQuit: () -> Void
    let onOpenThread: (String) -> Void
    private static let modes = [("overall", "All %"), ("providers", "C·L·A"), ("cook_first", "#1"), ("urgent_reset", "Timer")]
    private var remoteIsOn: Bool { store.remote?.enabled ?? false }
    private var remoteDot: Color { guard let r = store.remote, r.enabled else { return Color.primary.opacity(0.25) }; return r.listening ? NocapPalette.green : NocapPalette.amber }

    private func banner(icon: String, iconColor: Color, bg: Color, text: String, lineLimit: Int? = 2,
                        button: (String, () -> Void)? = nil) -> some View {
        HStack(spacing: 8) {
            Image(systemName: icon).font(.system(size: 11)).foregroundColor(iconColor)
            Text(text).font(.system(size: 11, weight: button != nil ? .semibold : .medium)).lineLimit(lineLimit)
            Spacer()
            if let (title, action) = button {
                Button(title, action: action).font(.system(size: 10, weight: .semibold)).buttonStyle(.borderedProminent).controlSize(.mini)
            }
        }.padding(.horizontal, 14).padding(.vertical, 7).background(bg)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                NocapLogoBadge(size: 18)
                Text("nocap").font(.system(size: 13, weight: .semibold))
                Spacer()
                if let dash = store.dashboard, let pct = computeOverallRemainingPercent(dash) {
                    Text("\(pct)% left").font(.system(size: 11, weight: .semibold, design: .monospaced)).foregroundColor(.secondary)
                }
                let unreadNotifs = store.dashboard?.unread_notifications_count ?? 0
                Button(action: onOpenNotifications) {
                    Image(systemName: unreadNotifs > 0 ? "bell.badge.fill" : "bell").font(.system(size: 11, weight: .medium)).foregroundColor(unreadNotifs > 0 ? .red : .primary)
                }.buttonStyle(.plain)
                    .help(unreadNotifs > 0 ? "Notification History (\(unreadNotifs) unread)" : "Notification History")
                    .accessibilityLabel(unreadNotifs > 0 ? "Notification History, \(unreadNotifs) unread" : "Notification History")
                Button(action: onOpenSettings) { Image(systemName: "gearshape").font(.system(size: 11, weight: .medium)) }.buttonStyle(.plain).help("Settings & Updates (⌘,)")
                Button(action: { store.refresh(forceBackend: true) }) { Image(systemName: "arrow.clockwise").font(.system(size: 11, weight: .medium)) }
                    .buttonStyle(.plain).disabled(store.loading).help("Refresh all")
            }.padding(.horizontal, 14).padding(.vertical, 10)
            Divider()

            if store.updateAvailable {
                banner(icon: "arrow.up.circle.fill", iconColor: NocapPalette.green, bg: NocapPalette.green.opacity(0.10),
                       text: store.isUpdating ? "Updating nocap..." : "Update available\(store.latestVersion.map { " (v\($0))" } ?? "")",
                       button: store.isUpdating ? nil : ("Update", { store.applyUpdate() }))
                Divider()
            }

            if let dash = store.dashboard {
                let incidents = (dash.service_status ?? []).filter { $0.indicator != "none" && $0.indicator != "unknown" }
                if !incidents.isEmpty {
                    banner(icon: "exclamationmark.triangle.fill", iconColor: .orange, bg: Color.orange.opacity(0.12),
                           text: incidents.map { "\($0.name): \($0.description)" }.joined(separator: " · "))
                        .contentShape(Rectangle())
                        .onTapGesture { if let u = incidents.first.flatMap({ URL(string: $0.url) }), u.scheme == "https" || u.scheme == "http" { NSWorkspace.shared.open(u) } }
                    Divider()
                }
                if let ar = autoRedeemPopoverCopy(dash) {
                    HStack(alignment: .top, spacing: 8) {
                        Image(systemName: ar.keepAwake ? "bolt.circle.fill" : "bolt.circle").font(.system(size: 11)).foregroundColor(NocapPalette.amber).padding(.top, 1)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(ar.title).font(.system(size: 11, weight: .semibold)).lineLimit(1)
                            Text(ar.detail).font(.system(size: 9.5)).foregroundColor(.secondary).lineLimit(2)
                        }
                        Spacer(minLength: 0)
                    }.padding(.horizontal, 14).padding(.vertical, 7).background(NocapPalette.amber.opacity(0.10))
                        .contentShape(Rectangle()).onTapGesture(perform: onOpenWindow)
                    Divider()
                }
                if let top = dash.recommendations.first {
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 6) {
                            Text("01").font(.system(size: 10, weight: .semibold, design: .monospaced)).foregroundColor(.secondary)
                            Circle().fill(providerColor(top.provider)).frame(width: 6, height: 6)
                            Text(nativeDisplayText(top.label)).font(.system(size: 12, weight: .semibold)).lineLimit(1)
                            Spacer()
                            Text(top.tier_label).font(.system(size: 10, weight: .medium, design: .monospaced)).foregroundColor(.secondary)
                        }
                        Text(top.headline).font(.system(size: 11)).foregroundColor(.secondary).lineLimit(2)
                    }.padding(.horizontal, 14).padding(.vertical, 10).background(Color.primary.opacity(0.03))
                    Divider()
                }
                ScrollView {
                    VStack(spacing: 0) {
                        ForEach(dash.accounts) { acc in
                            AccountPopoverRow(acc: acc, onSwitchCodex: { store.activateCodexAccount(id: acc.id) }, onTap: onOpenWindow)
                            Divider().padding(.leading, 14)
                        }
                    }
                }.frame(maxHeight: 230)
            } else {
                VStack(spacing: 6) {
                    ProgressView().scaleEffect(0.7)
                    Text(store.errorText ?? "Connecting...").font(.system(size: 11)).foregroundColor(.secondary)
                }.frame(maxWidth: .infinity).padding(24)
            }
            Divider()

            HStack(spacing: 4) {
                let currentMode = store.dashboard?.menu_bar_mode ?? "overall"
                ForEach(Self.modes, id: \.0) { id, title in
                    Button(action: { store.setMenuBarMode(id) }) {
                        Text(title).font(.system(size: 10, weight: currentMode == id ? .bold : .medium, design: .monospaced))
                            .frame(maxWidth: .infinity).padding(.vertical, 4)
                            .background(RoundedRectangle(cornerRadius: 5).fill(currentMode == id ? Color.accentColor.opacity(0.18) : Color.primary.opacity(0.04)))
                            .foregroundColor(currentMode == id ? .primary : .secondary)
                    }.buttonStyle(.plain)
                }
            }.padding(.horizontal, 12).padding(.vertical, 6)
            Divider()

            if store.pendingApprovalCount > 0, let tid = store.pendingApprovalThreadID {
                banner(icon: "lock.shield.fill", iconColor: .orange, bg: Color.orange.opacity(0.12),
                       text: store.pendingApprovalCount == 1 ? "1 approval waiting" : "\(store.pendingApprovalCount) approvals waiting",
                       button: ("Review", { onOpenThread(tid) }))
                Divider()
            }

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 8) {
                    Image(systemName: "iphone").font(.system(size: 11)).foregroundColor(.secondary)
                    VStack(alignment: .leading, spacing: 1) {
                        Text("Mobile Remote").font(.system(size: 11)).foregroundColor(.secondary)
                        HStack(spacing: 4) {
                            Circle().fill(remoteDot).frame(width: 5, height: 5)
                            Text(store.remoteBusy ? "Working…" : remoteStatusSummary(store.remote))
                                .font(.system(size: 9.5, weight: .medium, design: .monospaced)).foregroundColor(.secondary).lineLimit(1)
                        }
                    }
                    Spacer()
                    Button("Pair…", action: onOpenPairing).font(.system(size: 9.5, weight: .semibold)).buttonStyle(.bordered).controlSize(.mini).help("Open mobile pairing (QR) in the dashboard")
                    Toggle("", isOn: Binding(get: { remoteIsOn }, set: { store.setRemoteEnabled($0) }))
                        .labelsHidden().toggleStyle(.switch).controlSize(.mini).disabled(store.remoteBusy || store.remote == nil)
                        .help(remoteIsOn ? "Turn off remote mobile access" : "Turn on remote mobile access")
                }
                if let problem = store.remoteError ?? (remoteIsOn ? store.remote?.last_error : nil), !problem.isEmpty {
                    Text(problem).font(.system(size: 9.5)).foregroundColor(NocapPalette.red).lineLimit(2)
                } else if remoteIsOn {
                    Text("Mac stays awake while remote is on (a closed lid on battery still sleeps).").font(.system(size: 9.5)).foregroundColor(.secondary).lineLimit(2)
                }
            }.padding(.horizontal, 14).padding(.vertical, 6)
            Divider()

            HStack {
                Image(systemName: "power").font(.system(size: 11)).foregroundColor(.secondary)
                Text("Launch at Login").font(.system(size: 11)).foregroundColor(.secondary)
                Spacer()
                Toggle("", isOn: Binding(get: { store.launchAtLogin }, set: { _ in store.toggleLaunchAtLogin() })).labelsHidden().toggleStyle(.switch).controlSize(.mini)
            }.padding(.horizontal, 14).padding(.vertical, 6)
            Divider()

            HStack(spacing: 8) {
                Button("Open Dashboard", action: onOpenWindow).font(.system(size: 11, weight: .semibold)).buttonStyle(.borderedProminent).controlSize(.small)
                Button("Browser", action: onOpenBrowser).font(.system(size: 11)).buttonStyle(.bordered).controlSize(.small)
                Spacer()
                Button("Quit", action: onQuit).font(.system(size: 11)).buttonStyle(.plain).foregroundColor(.secondary)
            }.padding(.horizontal, 12).padding(.vertical, 9)
        }.frame(width: 340)
    }
}

// MARK: - Unified Billing & API Credit Sync Controller

final class BillingSyncController: NSObject, WKNavigationDelegate, WKUIDelegate, NSWindowDelegate {
    enum Kind { case google, claude(expectedOrgUuid: String?), apiCredit(provider: String) }

    let kind: Kind; let accountId: String; let email: String?; let interactive: Bool
    var onFinished: (([String: Any]?) -> Void)?
    private var expectedOrgUuid: String?, triedGoogleOneFallback = false, redirectedToTarget = false
    private var window: NSWindow?, statusLabel: NSTextField?, webView: WKWebView?
    private var pollTimer: Timer?, timeoutWorkItem: DispatchWorkItem?, parseTask: URLSessionDataTask?
    private var matchedResult: [String: Any]?, isCompleted = false, inFlightParse = false, notFoundChecks = 0

    // Shared JS helpers: bounded fetchJSON + email picker preferring expectedEmail and ignoring support@/noreply@/billing@.
    private static let sharedJS = #"""
    async function fetchJSON(p){const c=new AbortController(),t=setTimeout(()=>c.abort(),2200);try{const r=await fetch(p,{credentials:'include',mode:'same-origin',redirect:'error',signal:c.signal});return r.ok?await r.json():null;}catch{return null;}finally{clearTimeout(t);}}
    function pickEmail(text,expected){const all=(text.match(/[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}/gi)||[]);const exp=(expected||'').toLowerCase();if(exp){const m=all.find(e=>e.toLowerCase()===exp);if(m)return m;}return all.find(e=>!/^(support|help|noreply|no-reply|donotreply|billing|privacy|legal|sales|security|contact|info|hello|abuse|press|team)@/i.test(e))||'';}
    """#

    init(kind: Kind, accountId: String, email: String?, interactive: Bool) {
        self.kind = kind; self.accountId = accountId; self.interactive = interactive
        self.email = email?.trimmingCharacters(in: .whitespacesAndNewlines)
        if case .claude(let org) = kind { self.expectedOrgUuid = org }
        super.init()
    }

    private var accountKey: String { email.flatMap { $0.isEmpty ? nil : $0 } ?? accountId }
    private var emailSuffix: String { email.flatMap { $0.isEmpty ? nil : " — \($0)" } ?? "" }
    private var providerDisplay: String {
        switch kind {
        case .google: return "Google"; case .claude: return "Claude"
        case .apiCredit(let p): return p == "codex" ? "OpenAI Platform" : p == "claude" ? "Claude Console" : "Google Cloud Billing"
        }
    }
    private var targetURLString: String {
        switch kind {
        case .google:
            let play = "https://play.google.com/store/account/subscriptions?hl=en"
            if interactive, let em = email, !em.isEmpty,
               let e1 = em.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed),
               let e2 = play.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) {
                return "https://accounts.google.com/AccountChooser?Email=\(e1)&continue=\(e2)"
            }
            return play
        case .claude: return "https://claude.ai/settings/billing"
        case .apiCredit(let p):
            if p == "codex" { return "https://platform.openai.com/settings/organization/billing/credit-grants" }
            if p == "claude" { return "https://platform.claude.com/spending/billing" }
            if interactive, let em = email, !em.isEmpty, let enc = em.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) { return "https://console.cloud.google.com/billing?authuser=\(enc)" }
            return "https://console.cloud.google.com/billing"
        }
    }
    private var initialBanner: String {
        let em = email.flatMap { $0.isEmpty ? nil : $0 }
        switch kind {
        case .google: return "🔐 \(em ?? "Google") 계정으로 로그인하면 결제일을 자동으로 읽어 창이 닫힙니다"
        case .claude: return em.map { "🔐 \($0) 계정으로 claude.ai에 로그인하면 결제일을 자동으로 읽어 창이 닫힙니다" } ?? "🔐 claude.ai에 로그인하면 결제일을 자동으로 읽어 창이 닫힙니다"
        case .apiCredit: return em.map { "🔐 \($0) 계정으로 \(providerDisplay)에 로그인하면 실제 크레딧 잔액을 자동으로 읽어 창이 닫힙니다" } ?? "🔐 \(providerDisplay)에 로그인하면 실제 크레딧 잔액을 자동으로 읽어 창이 닫힙니다"
        }
    }
    private static func dataStoreUUID(for storeKey: String) -> UUID {
        var b = Array(SHA256.hash(data: Data(storeKey.utf8)).prefix(16)); b[6] = (b[6] & 0x0F) | 0x50; b[8] = (b[8] & 0x3F) | 0x80
        return UUID(uuid: (b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]))
    }

    func start() {
        let storeKey: String = switch kind {
        case .google: "nocap-google-billing:\(accountKey.lowercased())"
        case .claude: "nocap-claude-billing:\(accountKey.lowercased())"
        case .apiCredit(let p): "nocap-api-credits-\(p):\(accountKey.lowercased())"
        }
        let cfg = WKWebViewConfiguration(); cfg.preferences.javaScriptCanOpenWindowsAutomatically = true
        if #available(macOS 14.0, *) { cfg.websiteDataStore = WKWebsiteDataStore(forIdentifier: Self.dataStoreUUID(for: storeKey)) }
        else if case .claude = kind { cfg.websiteDataStore = .nonPersistent() }

        let wv = WKWebView(frame: NSRect(x: 0, y: 0, width: 540, height: 640), configuration: cfg)
        wv.customUserAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15"
        wv.navigationDelegate = self; wv.uiDelegate = self; webView = wv

        if interactive {
            let container = NSView(frame: NSRect(x: 0, y: 0, width: 540, height: 684))
            let banner = NSView(frame: NSRect(x: 0, y: 640, width: 540, height: 44))
            banner.wantsLayer = true; banner.layer?.backgroundColor = NSColor.windowBackgroundColor.cgColor; banner.autoresizingMask = [.width, .minYMargin]
            let label = NSTextField(labelWithString: initialBanner)
            label.font = .systemFont(ofSize: 12, weight: .medium); label.textColor = .labelColor; label.lineBreakMode = .byTruncatingTail
            label.frame = NSRect(x: 14, y: 12, width: 512, height: 20); label.autoresizingMask = [.width]
            banner.addSubview(label); statusLabel = label
            wv.autoresizingMask = [.width, .height]; container.addSubview(wv); container.addSubview(banner)

            let win = NSWindow(contentRect: container.frame, styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
            win.minSize = NSSize(width: 440, height: 520)
            win.title = { if case .apiCredit = kind { return "\(providerDisplay) API 크레딧 잔액 자동 동기화\(emailSuffix)" }; return "\(providerDisplay) 구독 결제일 자동 인식\(emailSuffix)" }()
            win.center(); win.isReleasedWhenClosed = false; win.delegate = self; win.contentView = container
            win.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps: true); window = win
        } else {
            let t = DispatchWorkItem { [weak self] in self?.finish(result: nil) }
            timeoutWorkItem = t; DispatchQueue.main.asyncAfter(deadline: .now() + 18.0, execute: t)
        }
        if let url = URL(string: targetURLString) { wv.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)) }
        pollTimer = Timer.scheduledTimer(withTimeInterval: 1.3, repeats: true) { [weak self] _ in self?.inspectCurrentPageIfReady() }
    }

    private func shouldAbortSilent(to url: URL) -> Bool {
        let host = url.host?.lowercased() ?? "", path = url.path.lowercased()
        switch kind {
        case .google: return host.contains("accounts.google.com")
        case .claude: return ["accounts.google.com", "challenges.cloudflare.com", "auth.claude.ai"].contains(host) || ["/login", "/signin", "/oauth", "/auth"].contains { path.hasPrefix($0) }
        case .apiCredit: return ["auth.openai.com", "auth0.openai.com", "accounts.google.com", "auth.claude.ai", "challenges.cloudflare.com"].contains(host) || ["/login", "/signin", "/u/login", "/oauth"].contains { path.hasPrefix($0) }
        }
    }

    private func isTargetHost(_ host: String) -> Bool {
        switch kind {
        case .google: return host == "play.google.com" || host == "one.google.com"
        case .claude: return host == "claude.ai" || host.hasSuffix(".claude.ai")
        case .apiCredit(let p):
            return p == "codex" ? (host == "platform.openai.com" || host.hasSuffix(".openai.com"))
                : p == "claude" ? (host == "platform.claude.com" || host == "console.anthropic.com" || host.hasSuffix(".claude.com"))
                : host == "console.cloud.google.com"
        }
    }

    private func submitParse(pathSuffix: String, payload: [String: Any], timeout: TimeInterval = 4.0, handle: @escaping ([String: Any]) -> Void) {
        guard let enc = NocapEndpoint.pathSegment(accountId), let req = NocapEndpoint.jsonRequest("accounts/\(enc)/\(pathSuffix)", body: payload, timeout: timeout) else { inFlightParse = false; return }
        inFlightParse = true
        let task = URLSession.shared.dataTask(with: req) { [weak self] data, resp, _ in
            DispatchQueue.main.async {
                guard let self, !self.isCompleted else { return }
                self.parseTask = nil; self.inFlightParse = false
                guard let http = resp as? HTTPURLResponse, http.statusCode == 200, let data, let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return }
                handle(obj)
            }
        }
        parseTask = task; task.resume()
    }

    private func markMatched(_ obj: [String: Any], delay: TimeInterval = 0.35, banner: String) {
        matchedResult = obj
        guard interactive else { finish(result: obj); return }
        inFlightParse = true; statusLabel?.stringValue = banner
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in self?.finish(result: obj) }
    }

    func windowWillClose(_ n: Notification) { if !isCompleted { finish(result: nil) } }
    func cancel() { finish(result: nil) }
    deinit { pollTimer?.invalidate(); timeoutWorkItem?.cancel() }

    private func finish(result: [String: Any]?) {
        guard !isCompleted else { return }
        isCompleted = true; pollTimer?.invalidate(); pollTimer = nil; timeoutWorkItem?.cancel(); timeoutWorkItem = nil
        parseTask?.cancel(); parseTask = nil; webView?.stopLoading(); webView?.navigationDelegate = nil; webView?.uiDelegate = nil
        let win = window; window = nil; webView = nil; win?.delegate = nil; win?.orderOut(nil); win?.close()
        let cb = onFinished; onFinished = nil; cb?(matchedResult ?? result)
    }

    func webView(_ wv: WKWebView, didReceiveServerRedirectForProvisionalNavigation n: WKNavigation!) {
        if !interactive, let url = wv.url, shouldAbortSilent(to: url) { finish(result: nil) }
    }
    func webView(_ wv: WKWebView, createWebViewWith c: WKWebViewConfiguration, for a: WKNavigationAction, windowFeatures f: WKWindowFeatures) -> WKWebView? {
        if a.targetFrame == nil { wv.load(a.request) }; return nil
    }
    func webView(_ wv: WKWebView, decidePolicyFor a: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        guard let url = a.request.url else { decisionHandler(.cancel); return }
        if !interactive && shouldAbortSilent(to: url) { decisionHandler(.cancel); DispatchQueue.main.async { [weak self] in self?.finish(result: nil) }; return }
        decisionHandler((url.scheme?.lowercased() == "https" || url.absoluteString == "about:blank") ? .allow : .cancel)
    }
    func webView(_ wv: WKWebView, didFinish n: WKNavigation!) {
        guard matchedResult == nil else { return }
        let host = wv.url?.host?.lowercased() ?? ""
        switch kind {
        case .google:
            if host.contains("accounts.google.com") { statusLabel?.stringValue = initialBanner }
            else if isTargetHost(host) { statusLabel?.stringValue = "🔎 Google 정기 결제 내역에서 결제일을 읽는 중..."; inspectCurrentPageIfReady() }
        case .claude:
            notFoundChecks = 0
            statusLabel?.stringValue = wv.url?.path == "/settings/billing" ? "🔎 Claude 결제 설정에서 재결제일을 읽는 중..." : initialBanner
            inspectCurrentPageIfReady()
        case .apiCredit:
            notFoundChecks = 0
            statusLabel?.stringValue = isTargetHost(host) ? "🔎 \(providerDisplay)에서 실제 API 크레딧 잔액을 읽는 중..." : initialBanner
            inspectCurrentPageIfReady()
        }
    }

    private func evalAsync(_ wv: WKWebView, url: URL, js: String, args: [String: Any], _ handle: @escaping ([String: Any]) -> Void) {
        inFlightParse = true
        wv.callAsyncJavaScript(js, arguments: args, in: nil, in: .defaultClient) { [weak self] res in
            guard let self, !self.isCompleted else { return }
            self.inFlightParse = false
            guard wv.url == url, case .success(let v) = res, let page = v as? [String: Any] else { return }
            if page["isLoginPage"] as? Bool == true {
                self.statusLabel?.stringValue = self.initialBanner
                if !self.interactive { self.finish(result: nil) }
                return
            }
            handle(page)
        }
    }

    private func handleNotFound(_ obj: [String: Any], limit: Int, message: String) {
        notFoundChecks += 1
        if notFoundChecks >= limit {
            guard interactive else { finish(result: obj); return }
            statusLabel?.stringValue = message
        }
    }

    private func inspectCurrentPageIfReady() {
        guard !isCompleted, !inFlightParse, let wv = webView, let url = wv.url else { return }
        if shouldAbortSilent(to: url) { if !interactive { finish(result: nil) }; return }
        guard url.scheme == "https", isTargetHost(url.host?.lowercased() ?? "") else { return }

        switch kind {
        case .google:
            let js = """
            (()=>{const el=document.querySelector('button[aria-label*="@"],a[aria-label*="@"]');const emailLabel=el?(el.getAttribute('aria-label')||''):'';
            const rows=Array.from(document.querySelectorAll("tr,[role='row'],[role='dialog'],[role='listitem']")).map(e=>(e.innerText||'').trim()).filter(Boolean).slice(0,40);
            return{ready:document.readyState||'',hasSignInLink:Boolean(document.querySelector('a[href*="ServiceLogin"],a[href*="accounts.google.com/v3/signin"]'))&&!emailLabel,
            emailLabel,rows,bodyText:document.body?(document.body.innerText||'').slice(0,12000):''};})()
            """
            inFlightParse = true
            wv.evaluateJavaScript(js) { [weak self] val, _ in
                guard let self, !self.isCompleted else { return }
                guard let d = val as? [String: Any] else { self.inFlightParse = false; return }
                if d["hasSignInLink"] as? Bool == true {
                    self.inFlightParse = false
                    if !self.interactive { self.finish(result: nil) }
                    else if let u = URL(string: "https://accounts.google.com/ServiceLogin?continue=https%3A%2F%2Fplay.google.com%2Fstore%2Faccount%2Fsubscriptions%3Fhl%3Den") { wv.load(URLRequest(url: u)) }
                    return
                }
                let ready = d["ready"] as? String ?? ""
                self.submitParse(pathSuffix: "google-billing-parse", payload: ["rows": d["rows"] as? [String] ?? [], "body_text": d["bodyText"] as? String ?? "",
                                                                               "detected_email": d["emailLabel"] as? String ?? "", "force_override_manual": self.interactive]) { [weak self] obj in
                    guard let self, let st = obj["status"] as? String else { return }
                    if st == "matched" { self.markMatched(obj, banner: "✅ 결제일 자동 연동 완료! (\(obj["next_renewal_date"] as? String ?? ""))") }
                    else if st == "email_mismatch" {
                        if !self.interactive { self.finish(result: nil) }
                        else { self.statusLabel?.stringValue = "⚠️ 현재 \(obj["detected_email"] as? String ?? "") 로그인됨 — 우측 상단에서 \(obj["expected_email"] as? String ?? "") 계정을 선택해 주세요" }
                    } else if ready == "complete" {
                        self.notFoundChecks += 1
                        if !self.triedGoogleOneFallback && self.notFoundChecks >= 3 {
                            self.triedGoogleOneFallback = true; self.notFoundChecks = 0
                            if let u = URL(string: "https://one.google.com/settings?hl=en") { self.webView?.load(URLRequest(url: u)) }
                        } else if self.triedGoogleOneFallback && self.notFoundChecks >= 4 {
                            if !self.interactive { self.finish(result: nil) }
                            else { self.statusLabel?.stringValue = "ℹ️ 이 계정에서 활성 Google AI / Google One 정기 결제를 찾지 못했습니다" }
                        }
                    }
                }
            }

        case .claude:
            guard notFoundChecks < 5 || url.path != "/settings/billing" else { return }
            let js = """
            const {protocol,hostname,pathname}=location;
            if(protocol!=='https:'||!(hostname==='claude.ai'||hostname.endsWith('.claude.ai'))||/^\\/(login|oauth|auth)/i.test(pathname))return null;
            const ready=document.readyState,isLoginPage=Array.from(document.querySelectorAll('input[name="email"],button')).some(el=>el.getClientRects().length&&(el.matches('input,form[action*="/login"] button')||/^(log in|sign in|continue with google)$/i.test(el.innerText.trim())));
            if(isLoginPage||!/^\\/settings\\/billing\\/?$/.test(pathname))return{ready,isLoginPage};
            \(Self.sharedJS)
            const [account,orgs]=await Promise.all([fetchJSON('/api/account'),fetchJSON('/api/organizations')]);
            let detectedEmail=account?.email_address||account?.email||(await fetchJSON('/api/bootstrap'))?.account?.email_address||'';
            const list=Array.isArray(orgs)?orgs.filter(o=>typeof o?.uuid==='string'&&o.uuid):[];
            const org=list.find(o=>o.uuid.toLowerCase()===expectedOrgUuid.toLowerCase())||list.find(o=>Array.isArray(o.capabilities)&&o.capabilities.includes('chat'))||list[0];
            let subscriptionJson=null;
            if(org){const p='/api/organizations/'+encodeURIComponent(org.uuid);for(const s of ['/subscription_details','/billing']){const d=await fetchJSON(p+s);if(d&&typeof d==='object'&&Object.keys(d).length){subscriptionJson=d;break;}}subscriptionJson??=org;}
            const bodyText=document.body?(document.body.innerText||'').slice(0,12000):'';
            detectedEmail||=pickEmail(bodyText,expectedEmail);
            return{ready,isLoginPage,detectedEmail,detectedOrgUuid:org?.uuid||'',subscriptionJson,bodyText};
            """
            evalAsync(wv, url: url, js: js, args: ["expectedOrgUuid": expectedOrgUuid ?? "", "expectedEmail": email ?? ""]) { [weak self] page in
                guard let self else { return }
                guard let bodyText = page["bodyText"] as? String else {
                    if page["ready"] as? String == "complete", ["/", "", "/new"].contains(url.path), !wv.isLoading { wv.load(URLRequest(url: URL(string: self.targetURLString)!)) }
                    return
                }
                var payload: [String: Any] = ["detected_email": page["detectedEmail"] as? String ?? "", "detected_org_uuid": page["detectedOrgUuid"] as? String ?? "",
                                              "body_text": bodyText, "force_override_manual": self.interactive]
                if let sub = page["subscriptionJson"], !(sub is NSNull) { payload["subscription_json"] = sub }
                let complete = page["ready"] as? String == "complete"
                self.submitParse(pathSuffix: "claude-billing-parse", payload: payload) { [weak self] obj in
                    guard let self else { return }
                    switch obj["status"] as? String {
                    case "matched": self.markMatched(obj, banner: "✅ Claude 결제일 자동 연동 완료! (\(obj["next_renewal_date"] as? String ?? ""))")
                    case "email_mismatch", "account_mismatch":
                        guard self.interactive else { self.finish(result: obj); return }
                        self.notFoundChecks = 0; self.expectedOrgUuid = obj["expected_org_uuid"] as? String ?? self.expectedOrgUuid
                        let exp = obj["expected_email"] as? String ?? self.email ?? self.expectedOrgUuid ?? self.accountId
                        let det = [obj["detected_email"], obj["detected_org_uuid"], payload["detected_email"], payload["detected_org_uuid"]].compactMap { $0 as? String }.first { !$0.isEmpty } ?? "?"
                        self.statusLabel?.stringValue = "⚠️ 다른 Claude 계정(\(det))으로 로그인되어 있습니다 — \(exp) 계정으로 전환해 주세요"
                    case "not_found" where complete:
                        self.handleNotFound(obj, limit: 5, message: "ℹ️ Claude 결제 설정에서 재결제일을 찾지 못했습니다. 구독 정보를 확인해 주세요")
                    default: break
                    }
                }
            }

        case .apiCredit(let provider):
            guard notFoundChecks < 8 else { return }
            let js = """
            const {protocol,pathname}=location;
            if(protocol!=='https:'||/^\\/(login|signin|oauth|auth)/i.test(pathname))return null;
            const ready=document.readyState,isLoginPage=Array.from(document.querySelectorAll('input[type="email"],input[name="email"],input[type="password"]')).some(el=>el.getClientRects().length>0);
            if(isLoginPage)return{ready,isLoginPage:true};
            \(Self.sharedJS)
            let jsonPayload=null,detectedEmail='';
            if(provider==='claude'){
              const [account,orgs]=await Promise.all([fetchJSON('/api/account'),fetchJSON('/api/organizations')]);
              detectedEmail=account?.email_address||account?.email||'';
              const list=Array.isArray(orgs)?orgs.filter(o=>typeof o?.uuid==='string'&&o.uuid):[];
              const org=list.find(o=>Array.isArray(o.capabilities)&&o.capabilities.includes('api'))||list[0];
              if(org?.uuid){const p='/api/organizations/'+encodeURIComponent(org.uuid);for(const s of ['/prepaid/credits','/credits','/billing/credits']){const d=await fetchJSON(p+s);if(d&&typeof d==='object'&&Object.keys(d).length){jsonPayload=d;break;}}}
            }
            const bodyText=document.body?(document.body.innerText||'').slice(0,16000):'';
            detectedEmail||=pickEmail(bodyText,expectedEmail);
            return{ready,isLoginPage:false,pathname,detectedEmail,jsonPayload,bodyText};
            """
            evalAsync(wv, url: url, js: js, args: ["provider": provider, "expectedEmail": email ?? ""]) { [weak self] page in
                guard let self else { return }
                let pn = (page["pathname"] as? String ?? "").lowercased()
                if !(pn.contains("/billing") || (provider == "claude" && pn.contains("/spending"))),
                   page["ready"] as? String == "complete", !self.redirectedToTarget, !wv.isLoading {
                    self.redirectedToTarget = true
                    if let u = URL(string: self.targetURLString) { wv.load(URLRequest(url: u)) }
                    return
                }
                guard let bodyText = page["bodyText"] as? String else { return }
                var payload: [String: Any] = ["detected_email": page["detectedEmail"] as? String ?? "", "body_text": bodyText]
                if let jp = page["jsonPayload"], !(jp is NSNull) { payload["json_payload"] = jp }
                let complete = page["ready"] as? String == "complete"
                self.submitParse(pathSuffix: "api-credits/web-balance-parse", payload: payload, timeout: 5) { [weak self] obj in
                    guard let self else { return }
                    switch obj["status"] as? String {
                    case "matched":
                        self.markMatched(obj, delay: 0.45, banner: String(format: "✅ 실제 API 크레딧 잔액 동기화 완료! ($%.2f 남음)", obj["remaining_usd"] as? Double ?? 0))
                    case "email_mismatch":
                        guard self.interactive else { self.finish(result: obj); return }
                        self.notFoundChecks = 0
                        self.statusLabel?.stringValue = "⚠️ 다른 계정(\(obj["detected_email"] as? String ?? "?"))으로 로그인되어 있습니다 — \(obj["expected_email"] as? String ?? self.email ?? self.accountId) 계정으로 전환해 주세요"
                    case "not_found" where complete:
                        self.handleNotFound(obj, limit: 8, message: "ℹ️ 크레딧 잔액을 찾지 못했습니다 — Credit Grants / Billing 화면을 열어두면 자동 인식합니다")
                    default: break
                    }
                }
            }
        }
    }
}

// MARK: - Voice Bridge (Lazy Speech & AVFoundation)

@MainActor
private final class LazyVoiceMessageProxy: NSObject, WKScriptMessageHandler {
    private var bridge: NocapVoiceBridge?
    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        let target = bridge ?? { let b = NocapVoiceBridge(); bridge = b; return b }()
        target.userContentController(controller, didReceive: message)
    }
    func stopAll() { bridge?.stopAll() }
}

@MainActor
final class NocapVoiceBridge: NSObject, WKScriptMessageHandler, AVSpeechSynthesizerDelegate {
    private final class ReplySynthesizer: AVSpeechSynthesizer { let playbackToken = UUID() }
    private weak var webView: WKWebView?
    private var engine: AVAudioEngine?, configObserver: NSObjectProtocol?, synthesizer: ReplySynthesizer?
    private var currentSpeechId, requestId: String?, sessionId = 0, latestTranscript = ""
    private var hasActiveTranscriber = false, hasTap = false, isStopping = false, extendedStopOnce = false, finishAutoSend = false
    private var recognizer: SFSpeechRecognizer?, request: SFSpeechAudioBufferRecognitionRequest?, task: SFSpeechRecognitionTask?
    private var analyzerCleanup: ((Bool) -> Void)?, silenceTimer, stopDeadline: DispatchWorkItem?
    private lazy var cachedVoices: [AVSpeechSynthesisVoice] = AVSpeechSynthesisVoice.speechVoices()

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame, NocapEndpoint.isLocalOrigin(message.frameInfo.securityOrigin),
              let body = message.body as? [String: Any], let action = body["action"] as? String else { return }
        webView = message.webView
        let id = body["requestId"] as? String ?? "", lang = body["lang"] as? String ?? "ko-KR"
        switch action {
        case "start": stopSpeaking(); clearRecognition(); requestId = id; finishAutoSend = body["autoSendOnSilence"] as? Bool ?? false; authorizeAndStart(lang, sessionId)
        case "stop" where id == requestId: stopAndCommit(autoSend: body["autoSend"] as? Bool ?? false)
        case "setAutoSendOnSilence" where id == requestId && !isStopping: finishAutoSend = body["autoSendOnSilence"] as? Bool ?? false; resetSilenceTimer()
        case "cancel" where id == requestId: finish(["type": "cancelled"])
        case "speak": if let sid = body["id"] as? String, let text = body["text"] as? String { speak(sid, text: text, lang: lang) }
        case "stopSpeak": stopSpeaking()
        default: break
        }
    }

    private func emit(_ event: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: event), let json = String(data: data, encoding: .utf8) else { return }
        let p = NocapEndpoint.port
        webView?.evaluateJavaScript(
            "if (location.origin === 'http://127.0.0.1:\(p)' || location.origin === 'http://localhost:\(p)') { window.__nocapVoiceEvent && window.__nocapVoiceEvent(\(json)) }",
            completionHandler: nil
        )
    }

    private func emitRecognition(_ event: [String: Any]) {
        guard let requestId else { return }
        var p = event; p["sessionId"] = sessionId; p["requestId"] = requestId; emit(p)
    }

    private nonisolated static func joinSegments(_ a: String, _ b: String) -> String {
        let l = a.trimmingCharacters(in: .whitespaces), r = b.trimmingCharacters(in: .whitespaces)
        return l.isEmpty ? r : r.isEmpty ? l : "\(l) \(r)"
    }

    private nonisolated static func sampleMeter(_ buffer: AVAudioPCMBuffer, lastSample: inout TimeInterval, report: @Sendable (Double) -> Void) {
        let now = ProcessInfo.processInfo.systemUptime
        guard now - lastSample >= 0.05, let samples = buffer.floatChannelData?[0], buffer.frameLength > 0 else { return }
        lastSample = now
        var energy: Float = 0
        for i in 0..<Int(buffer.frameLength) { let v = samples[i * buffer.stride]; energy += v * v }
        let level = max(0, min(1, (10 * log10(max(1e-10, Double(energy) / Double(buffer.frameLength))) + 50) / 50))
        report((level * 100).rounded() / 100)
    }

    private func handleTranscript(_ text: String, isFinal: Bool) {
        let changed = text != latestTranscript
        latestTranscript = text
        emitRecognition(["type": "result", "text": text, "isFinal": isFinal])
        if isFinal { finishTranscript(); return }
        if changed {
            if isStopping && !extendedStopOnce { extendedStopOnce = true; scheduleStopDeadline(afterMs: 140) }
            else { resetSilenceTimer() }
        }
    }

    private func authorizeAndStart(_ lang: String, _ sid: Int) {
        Task { @MainActor [weak self] in
            guard self?.sessionId == sid else { return }
            let micAllowed = await AVCaptureDevice.requestAccess(for: .audio)
            guard let self, self.sessionId == sid else { return }
            guard micAllowed else { self.finish(["type": "error", "code": "not-allowed"]); return }
            if #available(macOS 26.0, *), SpeechTranscriber.isAvailable { await self.beginSpeechAnalyzer(lang, sid); return }
            var status = SFSpeechRecognizer.authorizationStatus()
            if status == .notDetermined {
                status = await withCheckedContinuation { c in SFSpeechRecognizer.requestAuthorization { @Sendable s in c.resume(returning: s) } }
            }
            guard self.sessionId == sid else { return }
            guard status == .authorized else { self.finish(["type": "error", "code": "not-allowed"]); return }
            self.beginLegacyRecognition(lang, sid)
        }
    }

    @available(macOS 26.0, *)
    private nonisolated static func analyzerTap(targetFormat: AVAudioFormat?, continuation: AsyncStream<AnalyzerInput>.Continuation,
                                                report: @escaping @Sendable (Double) -> Void) -> AVAudioNodeTapBlock {
        var lastSample: TimeInterval = 0, converter: AVAudioConverter?, srcFmt: AVAudioFormat?
        return { buffer, _ in
            guard buffer.frameLength > 0 else { return }
            sampleMeter(buffer, lastSample: &lastSample, report: report)
            if let dstFmt = targetFormat, buffer.format != dstFmt {
                if converter == nil || srcFmt != buffer.format { converter = AVAudioConverter(from: buffer.format, to: dstFmt); srcFmt = buffer.format }
                guard let conv = converter,
                      let outBuf = AVAudioPCMBuffer(pcmFormat: dstFmt, frameCapacity: AVAudioFrameCount(ceil(Double(buffer.frameLength) * dstFmt.sampleRate / max(1, buffer.format.sampleRate))) + 32) else { return }
                var fed = false, err: NSError?
                conv.convert(to: outBuf, error: &err) { _, st in if fed { st.pointee = .noDataNow; return nil }; fed = true; st.pointee = .haveData; return buffer }
                if err == nil, outBuf.frameLength > 0 { continuation.yield(AnalyzerInput(buffer: outBuf)) }
            } else if let copy = AVAudioPCMBuffer(pcmFormat: buffer.format, frameCapacity: buffer.frameLength) {
                copy.frameLength = buffer.frameLength
                let srcList = UnsafeMutableAudioBufferListPointer(buffer.mutableAudioBufferList)
                let dstList = UnsafeMutableAudioBufferListPointer(copy.mutableAudioBufferList)
                guard srcList.count == dstList.count else { return }
                for i in 0..<srcList.count {
                    if let s = srcList[i].mData, let d = dstList[i].mData {
                        let n = min(Int(srcList[i].mDataByteSize), Int(dstList[i].mDataByteSize))
                        memcpy(d, s, n); dstList[i].mDataByteSize = UInt32(n)
                    }
                }
                continuation.yield(AnalyzerInput(buffer: copy))
            }
        }
    }

    @available(macOS 26.0, *)
    private func beginSpeechAnalyzer(_ lang: String, _ sid: Int) async {
        var locale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: lang))
        if locale == nil { locale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: "en-US")) }
        guard let locale else { beginLegacyRecognition(lang, sid); return }
        guard sessionId == sid else { return }
        let transcriber = SpeechTranscriber(locale: locale, transcriptionOptions: [], reportingOptions: [.volatileResults], attributeOptions: [])
        if await AssetInventory.status(forModules: [transcriber]) != .installed {
            do { if let req = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) { try await req.downloadAndInstall() } }
            catch { if sessionId == sid { finish(["type": "error", "code": "unavailable"]) }; return }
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
                    let full = Self.joinSegments(committed, String(result.text.characters))
                    if result.isFinal { committed = full }
                    self.handleTranscript(full, isFinal: false)
                }
                if let self, self.sessionId == sid { self.finishTranscript() }
            } catch {
                guard let self, self.sessionId == sid else { return }
                if Task.isCancelled || self.isStopping || !self.latestTranscript.isEmpty { self.finishTranscript() }
                else { self.finish(["type": "error", "code": "recognition-failed"]) }
            }
        }
        var finalized = false
        analyzerCleanup = { graceful in
            guard !finalized else { return }
            finalized = true; continuation.finish()
            if graceful { Task { try? await analyzer.finalizeAndFinishThroughEndOfInput() } }
            else { resultsTask.cancel(); Task { await analyzer.cancelAndFinishNow() } }
        }
        hasActiveTranscriber = true
        do { try await analyzer.start(inputSequence: stream) } catch { if sessionId == sid { finish(["type": "error", "code": "recognition-failed"]) }; return }
        guard sessionId == sid, startAudioEngine(sid: sid, tapBlock: Self.analyzerTap(targetFormat: targetFormat, continuation: continuation, report: meterHandler(sid: sid))) else { return }
        emitRecognition(["type": "listening"])
    }

    private func meterHandler(sid: Int) -> @Sendable (Double) -> Void {
        { [weak self] level in DispatchQueue.main.async { guard let self, self.sessionId == sid, !self.isStopping else { return }; self.emitRecognition(["type": "level", "level": level]) } }
    }

    private func startAudioEngine(sid: Int, tapBlock: @escaping AVAudioNodeTapBlock) -> Bool {
        let eng = AVAudioEngine(); engine = eng
        let input = eng.inputNode, format = input.outputFormat(forBus: 0)
        guard format.channelCount > 0, format.sampleRate > 0 else { finish(["type": "error", "code": "audio-capture"]); return false }
        configObserver = NotificationCenter.default.addObserver(forName: .AVAudioEngineConfigurationChange, object: eng, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.sessionId == sid else { return }
                if self.isStopping || !self.latestTranscript.isEmpty { self.finishTranscript() } else { self.finish(["type": "error", "code": "audio-capture"]) }
            }
        }
        input.installTap(onBus: 0, bufferSize: 1024, format: nil, block: tapBlock); hasTap = true
        do { eng.prepare(); try eng.start(); return true } catch { finish(["type": "error", "code": "audio-capture"]); return false }
    }

    private func beginLegacyRecognition(_ lang: String, _ sid: Int) {
        guard let rec = SFSpeechRecognizer(locale: Locale(identifier: lang)) ?? SFSpeechRecognizer(), rec.isAvailable else {
            finish(["type": "error", "code": "unavailable"]); return
        }
        recognizer = rec
        let req = SFSpeechAudioBufferRecognitionRequest(); request = req
        req.shouldReportPartialResults = true; req.requiresOnDeviceRecognition = rec.supportsOnDeviceRecognition; req.addsPunctuation = true
        let report = meterHandler(sid: sid); var lastSample: TimeInterval = 0
        guard startAudioEngine(sid: sid, tapBlock: { buf, _ in req.append(buf); Self.sampleMeter(buf, lastSample: &lastSample, report: report) }) else { return }
        hasActiveTranscriber = true; emitRecognition(["type": "listening"])
        task = rec.recognitionTask(with: req) { @Sendable [weak self] result, error in
            let text = result?.bestTranscription.formattedString, isFinal = result?.isFinal == true, nsErr = error as NSError?
            DispatchQueue.main.async {
                guard let self, self.sessionId == sid else { return }
                if let text { self.handleTranscript(text, isFinal: isFinal); if isFinal { return } }
                if let nsErr {
                    let desc = nsErr.localizedDescription.lowercased()
                    if (nsErr.domain == "kLSRErrorDomain" && nsErr.code == 201) || desc.contains("siri and dictation are disabled") {
                        self.finish(["type": "error", "code": "dictation-disabled"]); return
                    }
                    let quiet = [1110, 203, 216].contains(nsErr.code) || desc.contains("no speech") || desc.contains("cancel")
                    if self.isStopping || !self.latestTranscript.isEmpty || quiet { self.finishTranscript() }
                    else { self.finish(["type": "error", "code": "recognition-failed"]) }
                }
            }
        }
    }

    private func scheduleSessionWork(_ slot: ReferenceWritableKeyPath<NocapVoiceBridge, DispatchWorkItem?>, after: DispatchTimeInterval, _ action: @escaping (NocapVoiceBridge) -> Void) {
        self[keyPath: slot]?.cancel()
        let sid = sessionId
        let item = DispatchWorkItem { [weak self] in if let self, self.sessionId == sid { action(self) } }
        self[keyPath: slot] = item
        DispatchQueue.main.asyncAfter(deadline: .now() + after, execute: item)
    }
    private func resetSilenceTimer() {
        silenceTimer?.cancel()
        guard finishAutoSend, !isStopping, !latestTranscript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        scheduleSessionWork(\.silenceTimer, after: .milliseconds(1400)) { $0.stopAndCommit(autoSend: true) }
    }
    private func scheduleStopDeadline(afterMs: Int) { scheduleSessionWork(\.stopDeadline, after: .milliseconds(afterMs)) { $0.finishTranscript() } }
    private func stopInput(gracefulAnalyzer: Bool) {
        if let obs = configObserver { NotificationCenter.default.removeObserver(obs); configObserver = nil }
        if let eng = engine {
            if eng.isRunning { eng.stop() }
            if hasTap { eng.inputNode.removeTap(onBus: 0); hasTap = false; request?.endAudio() }
        }
        engine = nil; analyzerCleanup?(gracefulAnalyzer); if !gracefulAnalyzer { analyzerCleanup = nil }
    }
    private func stopAndCommit(autoSend: Bool) {
        guard !isStopping else { return }
        isStopping = true; extendedStopOnce = false; finishAutoSend = autoSend
        silenceTimer?.cancel(); stopInput(gracefulAnalyzer: true)
        guard hasActiveTranscriber else { finishTranscript(); return }
        scheduleStopDeadline(afterMs: 260)
    }
    private func finishTranscript() { finish(["type": "end", "text": latestTranscript, "autoSend": finishAutoSend]) }
    private func finish(_ event: [String: Any]) { emitRecognition(event); clearRecognition() }
    private func clearRecognition() {
        sessionId += 1; requestId = nil; silenceTimer?.cancel(); silenceTimer = nil; stopDeadline?.cancel(); stopDeadline = nil
        stopInput(gracefulAnalyzer: false); analyzerCleanup = nil; hasActiveTranscriber = false
        task?.cancel(); task = nil; request = nil; recognizer = nil; latestTranscript = ""; isStopping = false; extendedStopOnce = false
    }
    func stopAll() { if requestId != nil { finish(["type": "cancelled"]) }; stopSpeaking() }

    private func speak(_ id: String, text: String, lang: String) {
        stopAll()
        let prefix = lang.split(separator: "-").first?.lowercased()
        let voice = cachedVoices.filter { $0.language.split(separator: "-").first?.lowercased() == prefix }
            .max { ($0.quality.rawValue, $0.language == lang ? 1 : 0) < ($1.quality.rawValue, $1.language == lang ? 1 : 0) } ?? AVSpeechSynthesisVoice(language: lang)
        guard let voice else { emit(["type": "tts_error", "id": id]); return }
        let line = AVSpeechUtterance(string: text); line.voice = voice; line.rate = AVSpeechUtteranceDefaultSpeechRate
        currentSpeechId = id
        let speaker = ReplySynthesizer(); speaker.delegate = self; synthesizer = speaker; speaker.speak(line)
    }
    private func stopSpeaking() {
        guard let id = currentSpeechId else { return }
        emit(["type": "tts_end", "id": id]); currentSpeechId = nil; synthesizer?.delegate = nil; synthesizer?.stopSpeaking(at: .immediate); synthesizer = nil
    }
    private nonisolated func speechEvent(_ type: String, _ sender: AVSpeechSynthesizer) {
        guard let token = (sender as? ReplySynthesizer)?.playbackToken else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.synthesizer?.playbackToken == token, let id = self.currentSpeechId else { return }
            self.emit(["type": type, "id": id]); if type != "tts_start" { self.currentSpeechId = nil; self.synthesizer = nil }
        }
    }
    nonisolated func speechSynthesizer(_ s: AVSpeechSynthesizer, didStart u: AVSpeechUtterance) { speechEvent("tts_start", s) }
    nonisolated func speechSynthesizer(_ s: AVSpeechSynthesizer, didFinish u: AVSpeechUtterance) { speechEvent("tts_end", s) }
    nonisolated func speechSynthesizer(_ s: AVSpeechSynthesizer, didCancel u: AVSpeechUtterance) { speechEvent("tts_error", s) }
}

// MARK: - Web Navigation, Exports & Downloads

private struct ExportDestination {
    let finalURL, tempURL: URL
    private let replacingExisting: Bool
    init(_ url: URL) {
        finalURL = url
        tempURL = url.deletingLastPathComponent().appendingPathComponent(".nocap-tmp-" + UUID().uuidString)
        replacingExisting = FileManager.default.fileExists(atPath: url.path)
    }
    func publish() throws {
        if replacingExisting { _ = try FileManager.default.replaceItemAt(finalURL, withItemAt: tempURL) }
        else { try FileManager.default.moveItem(at: tempURL, to: finalURL) }
    }
    func discard() { try? FileManager.default.removeItem(at: tempURL) }
}

enum BackendHealth: Equatable { case ready, down, portConflict, stale(pid: pid_t?) }

final class WebNavigationDelegate: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler, WKDownloadDelegate {
    private let voiceProxy = LazyVoiceMessageProxy()
    var voiceMessageHandler: WKScriptMessageHandler { voiceProxy }
    func stopVoice() { voiceProxy.stopAll() }

    private var retryCount = 0, retryPending = false, loadGeneration = 0, retryGeneration = 0, healAttempts = 0, backendProblem: String?
    private var activeDownloads: [WKDownload] = [], exportDestinations: [ObjectIdentifier: ExportDestination] = [:], cancelledDownloads = Set<ObjectIdentifier>()

    var checkBackend: ((@escaping (BackendHealth) -> Void) -> Void)?
    var onDashboardFinished, onSyncRequested, onBackendUnreachable: (() -> Void)?
    var onBillingRequested: ((BillingSyncController.Kind, String, String?, Bool) -> Void)?
    var onBackendBroken: ((@escaping () -> Void) -> Void)?

    private static func isLocalDownloadSource(_ url: URL) -> Bool {
        let s = url.scheme?.lowercased() ?? ""
        if s == "data" { return true }
        if s == "blob" { let r = url.absoluteString.lowercased(); return r.hasPrefix("blob:http://127.0.0.1:4747/") || r.hasPrefix("blob:http://localhost:4747/") }
        return NocapEndpoint.isLocalURL(url)
    }

    func loadDashboard(in webView: WKWebView) { webView.load(URLRequest(url: NocapEndpoint.base, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)) }
    private func openSafeExternal(_ url: URL) { if let s = url.scheme?.lowercased(), s == "https" || s == "http" { NSWorkspace.shared.open(url) } }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame, let originURL = message.frameInfo.request.url, NocapEndpoint.isLocalURL(originURL) else { return }
        let body = message.body as? [String: Any], interactive = body?["interactive"] as? Bool ?? true, email = body?["email"] as? String
        if message.name == "nocapClaudeBilling" || (message.name == "nocapSync" && body?["action"] as? String == "syncClaudeBilling") {
            guard let id = body?["accountId"] as? String, !id.isEmpty else { return }
            let org = body?["expectedOrgUuid"] as? String
            DispatchQueue.main.async { [weak self] in self?.onBillingRequested?(.claude(expectedOrgUuid: org), id, email, interactive) }
        } else if message.name == "nocapSync" {
            DispatchQueue.main.async { [weak self] in self?.onSyncRequested?() }
        } else if message.name == "nocapGoogleBilling" {
            guard let id = body?["accountId"] as? String, !id.isEmpty else { return }
            DispatchQueue.main.async { [weak self] in self?.onBillingRequested?(.google, id, email, interactive) }
        } else if message.name == "nocapApiCreditBalance" {
            guard let id = body?["accountId"] as? String, !id.isEmpty, let prov = body?["provider"] as? String, !prov.isEmpty else { return }
            DispatchQueue.main.async { [weak self] in self?.onBillingRequested?(.apiCredit(provider: prov), id, email, interactive) }
        }
    }

    private func presentAlert(in window: NSWindow?, title: String = "nocap", message: String, style: NSAlert.Style = .informational,
                              cancel: Bool = false, accessory: NSView? = nil, completion: @escaping (NSApplication.ModalResponse) -> Void) {
        let a = NSAlert(); a.messageText = title; a.informativeText = message; a.alertStyle = style; a.addButton(withTitle: "OK")
        if cancel { a.addButton(withTitle: "Cancel") }
        a.accessoryView = accessory
        if let w = window, w.isVisible || title == "nocap" { a.beginSheetModal(for: w, completionHandler: completion) }
        else { completion(a.runModal()) }
    }

    func webView(_ webView: WKWebView, requestMediaCapturePermissionFor origin: WKSecurityOrigin, initiatedByFrame frame: WKFrameInfo,
                 type: WKMediaCaptureType, decisionHandler: @escaping (WKPermissionDecision) -> Void) {
        decisionHandler((frame.isMainFrame && NocapEndpoint.isLocalOrigin(origin) && type == .microphone) ? .grant : .deny)
    }
    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration, for action: WKNavigationAction,
                 windowFeatures: WKWindowFeatures) -> WKWebView? {
        if let url = action.request.url { openSafeExternal(url) }; return nil
    }
    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
        presentAlert(in: webView.window, message: message) { _ in completionHandler() }
    }
    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        presentAlert(in: webView.window, message: message, cancel: true) { completionHandler($0 == .alertFirstButtonReturn) }
    }
    func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String, defaultText: String?, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (String?) -> Void) {
        let input = NSTextField(frame: NSRect(x: 0, y: 0, width: 280, height: 24)); input.stringValue = defaultText ?? ""
        presentAlert(in: webView.window, message: prompt, cancel: true, accessory: input) { completionHandler($0 == .alertFirstButtonReturn ? input.stringValue : nil) }
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        guard let url = action.request.url else { decisionHandler(.cancel); return }
        if url.absoluteString == "about:blank" { decisionHandler(.allow); return }
        if action.shouldPerformDownload, Self.isLocalDownloadSource(url) { decisionHandler(.download); return }
        if NocapEndpoint.isLocalURL(url) {
            guard action.targetFrame?.isMainFrame == true else { decisionHandler(.allow); return }
            if url.host != NocapEndpoint.base.host {
                decisionHandler(.cancel)
                var comp = URLComponents(url: url, resolvingAgainstBaseURL: false); comp?.host = NocapEndpoint.base.host
                if let u = comp?.url { var req = action.request; req.url = u; webView.load(req) }
                return
            }
            guard let checkBackend else { decisionHandler(.cancel); return }
            checkBackend { [weak self, weak webView] health in
                guard let self, let webView else { decisionHandler(.cancel); return }
                if health == .ready { self.backendProblem = nil; decisionHandler(.allow); return }
                decisionHandler(.cancel)
                let msg = health == .portConflict ? "Another service is using port 4747. Free the port to open nocap."
                    : ({ if case .stale = health { return "Could not verify a healthy nocap backend on port 4747." }; return "Waiting for nocap to start on port 4747." })()
                if self.backendProblem != msg { self.backendProblem = msg; webView.loadHTMLString("<h2>nocap</h2><p>\(msg)</p>", baseURL: nil) }
                else { self.scheduleRetry(webView) }
            }
            return
        }
        openSafeExternal(url); decisionHandler(.cancel)
    }

    func webView(_ webView: WKWebView, decidePolicyFor resp: WKNavigationResponse, decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        if let http = resp.response as? HTTPURLResponse {
            if resp.isForMainFrame {
                guard let url = http.url, NocapEndpoint.isLocalURL(url), url.host == NocapEndpoint.base.host else { decisionHandler(.cancel); return }
                if http.statusCode >= 400, healAttempts < 3 {
                    healAttempts += 1; decisionHandler(.cancel)
                    if let heal = onBackendBroken { heal { [weak self, weak webView] in DispatchQueue.main.async { if let self, let webView { self.loadDashboard(in: webView) } } } }
                    else { scheduleRetry(webView) }
                    return
                }
            }
            if let url = http.url, NocapEndpoint.isLocalURL(url), (200...299).contains(http.statusCode),
               ((http.value(forHTTPHeaderField: "Content-Disposition") ?? "").lowercased().hasPrefix("attachment") || !resp.canShowMIMEType) {
                decisionHandler(.download); return
            }
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        if backendProblem != nil { scheduleRetry(webView); return }
        retryCount = 0; healAttempts = 0; loadGeneration &+= 1
        if let url = webView.url, NocapEndpoint.isLocalURL(url) { onDashboardFinished?() }
    }
    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) { voiceProxy.stopAll() }
    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) { voiceProxy.stopAll(); retryCount = 0; loadGeneration &+= 1; loadDashboard(in: webView) }

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) { track(download) }
    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse, didBecome download: WKDownload) { track(download) }
    private func track(_ d: WKDownload) { d.delegate = self; activeDownloads.append(d) }
    private func forget(_ d: WKDownload) { activeDownloads.removeAll { $0 === d }; cancelledDownloads.remove(ObjectIdentifier(d)) }

    func download(_ d: WKDownload, decideDestinationUsing response: URLResponse, suggestedFilename: String, completionHandler: @escaping (URL?) -> Void) {
        let cleaned = (suggestedFilename as NSString).lastPathComponent.trimmingCharacters(in: .whitespacesAndNewlines)
        let panel = NSSavePanel()
        panel.nameFieldStringValue = (cleaned.isEmpty || cleaned == "/") ? "nocap-export" : cleaned
        panel.canCreateDirectories = true; panel.isExtensionHidden = false
        panel.directoryURL = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
        let done: (NSApplication.ModalResponse) -> Void = { [weak self] r in
            guard let self, r == .OK, let dest = panel.url else { self?.cancelledDownloads.insert(ObjectIdentifier(d)); completionHandler(nil); return }
            let exp = ExportDestination(dest); self.exportDestinations[ObjectIdentifier(d)] = exp; completionHandler(exp.tempURL)
        }
        if let w = d.webView?.window, w.isVisible { panel.beginSheetModal(for: w, completionHandler: done) } else { done(panel.runModal()) }
    }

    func downloadDidFinish(_ d: WKDownload) {
        defer { forget(d) }
        guard let exp = exportDestinations.removeValue(forKey: ObjectIdentifier(d)) else { return }
        do { try exp.publish() } catch {
            exp.discard()
            presentAlert(in: d.webView?.window, title: "Couldn't save the file", message: error.localizedDescription, style: .warning) { _ in }
        }
    }

    func download(_ d: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        let cancelled = cancelledDownloads.contains(ObjectIdentifier(d)) || (error as NSError).code == NSURLErrorCancelled
        exportDestinations.removeValue(forKey: ObjectIdentifier(d))?.discard(); forget(d)
        if !cancelled { presentAlert(in: d.webView?.window, title: "Couldn't save the file", message: error.localizedDescription, style: .warning) { _ in } }
    }

    private func isBenignCancel(_ e: Error) -> Bool { let ns = e as NSError; return ns.code == NSURLErrorCancelled || (ns.domain == "WebKitErrorDomain" && ns.code == 102) }
    func webView(_ wv: WKWebView, didFailProvisionalNavigation n: WKNavigation!, withError e: Error) { if !isBenignCancel(e) { scheduleRetry(wv) } }
    func webView(_ wv: WKWebView, didFail n: WKNavigation!, withError e: Error) { if !isBenignCancel(e) { scheduleRetry(wv) } }

    private func scheduleRetry(_ webView: WKWebView) {
        retryGeneration = loadGeneration
        guard !retryPending else { return }
        retryPending = true
        let attempt = retryCount; retryCount = min(retryCount + 1, 1_000)
        if attempt >= 6, attempt % 3 == 0 { onBackendUnreachable?() }
        DispatchQueue.main.asyncAfter(deadline: .now() + (attempt < 6 ? 0.5 : min(8.0, pow(2.0, Double(attempt - 6))))) { [weak self, weak webView] in
            guard let self else { return }
            self.retryPending = false
            guard let webView, self.retryGeneration == self.loadGeneration, !webView.isLoading else { return }
            self.loadDashboard(in: webView)
        }
    }
}

// MARK: - AppDelegate

private enum PendingWebAction {
    case openThread(String), switchAccount(String), newChat, pairing, sessions, notifications, settings(String, checkUpdate: Bool)
    private func lit(_ s: String) -> String { String(decoding: try! JSONEncoder().encode(s), as: UTF8.self) }
    var script: String {
        let (h, a): (String, String) = switch self {
        case .openThread(let id): ("__nocapOpenThread", lit(id))
        case .switchAccount(let id): ("__nocapSwitchAccount", lit(id))
        case .newChat: ("__nocapNewChat", "")
        case .pairing: ("__nocapOpenPairing", "")
        case .sessions: ("__nocapOpenView", "'sessions'")
        case .notifications: ("__nocapOpenNotifications", "")
        case .settings(let t, let c): ("__nocapOpenSettings", "\(lit(t)), \(c)")
        }
        return "typeof window.\(h) === 'function' ? (window.\(h)(\(a)), true) : false"
    }
}

private struct WebActionQueue {
    private var actions: [PendingWebAction] = [], inFlight = false
    mutating func append(_ action: PendingWebAction) { actions.append(action) }
    mutating func beginDelivery() -> PendingWebAction? { guard !inFlight, let a = actions.first else { return nil }; inFlight = true; return a }
    mutating func finishDelivery(handled: Bool) { if handled, !actions.isEmpty { actions.removeFirst() }; inFlight = false }
}

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSPopoverDelegate, UNUserNotificationCenterDelegate {
    private struct SilentSyncJob { let kind: BillingSyncController.Kind; let accountId: String; let email: String? }

    private var statusItem: NSStatusItem!, popover: NSPopover!, lastStatusTitle = "--%"
    private var mainWindow: NSWindow?, webView: WKWebView?
    private let webDelegate = WebNavigationDelegate(), store = RadarStore()
    private let backendQueue = DispatchQueue(label: "local.nocap.backend"), backendStateLock = NSLock()
    private var backendProcess: Process?, isTerminating = false, isUpdateInProgress = false, lastBackendRestart = Date.distantPast, lastUnreachableRecovery = Date.distantPast
    private var notificationTimer, billingSyncTimer, apiCreditSyncTimer: Timer?, notificationInterval: TimeInterval = 0
    private var workspaceObservers: [NSObjectProtocol] = []
    private var isDrainingNotifications = false, isSystemAsleep = false, isScreenAsleep = false, isSessionLocked = false
    private var activeSyncs: [String: BillingSyncController] = [:], lastSilentSync: [String: Date] = [:]
    private var silentSyncQueue: [SilentSyncJob] = [], activeSilentSyncKey: String?
    private var suppressReopenUntil = Date.distantPast, pendingActions = WebActionQueue(), webHookRetries = 0
    private var pendingReopenWorkItem: DispatchWorkItem?, pendingFocusWorkItems: [DispatchWorkItem] = [], sleepAssertion: NSObjectProtocol?
    private lazy var cachedBundleVersion = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
    private static let apiCreditPairedKey = "nocap.apiCreditWebSyncPairedAccounts", pageZoomKey = "nocap.pageZoom", windowAutosave = "nocap.main", emptyJSONArray = Data("[]".utf8)

    private var canUseUserNotifications: Bool { Bundle.main.bundleURL.pathExtension == "app" && Bundle.main.bundleIdentifier != nil }
    private var isUIVisible: Bool { popover?.isShown == true || (mainWindow?.isVisible == true && mainWindow?.isMiniaturized != true) }
    private var isSuspended: Bool { isSystemAsleep || isScreenAsleep || isSessionLocked }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let background = CommandLine.arguments.contains("--background"), hadDuplicates = terminateDuplicateInstances()
        setupMainMenu(); setupNativeNotifications(); setupStatusBar(); observeWorkspaceLifecycle()
        store.onStatusChange = { [weak self] t in guard let self, self.lastStatusTitle != t else { return }; self.lastStatusTitle = t; self.statusItem.button?.title = t }
        store.onConnectionLost = { [weak self] in
            guard let self else { return }
            self.backendQueue.async { if Date().timeIntervalSince(self.lastBackendRestart) > 5.0 { self.lastBackendRestart = Date(); self.ensureBackendRunningLocked() } }
        }
        store.onKeepAwakeChange = { [weak self] keep in self?.updateSleepAssertion(keepAwake: keep); self?.refreshAdaptivePolling() }
        store.onUpdatingChange = { [weak self] upd in guard let self else { return }; self.backendStateLock.lock(); self.isUpdateInProgress = upd; self.backendStateLock.unlock() }
        store.onRemoteNeedsPairing = { [weak self] in self?.popover.performClose(nil); self?.enqueueWebAction(.pairing) }

        backendQueue.asyncAfter(deadline: .now() + (hadDuplicates ? 0.25 : 0.0)) { [weak self] in
            guard let self else { return }
            self.ensureBackendRunningLocked()
            DispatchQueue.main.async {
                self.syncAccessibilityStatus(); self.store.startPolling(cadence: self.desiredPollCadence())
                self.drainPendingNotifications(); self.refreshAdaptivePolling()
            }
        }
        if !background { openDashboardWindow() }
        refreshAdaptivePolling()
        DispatchQueue.main.asyncAfter(deadline: .now() + 8.0) { [weak self] in self?.enqueueSilentBillingSyncs(apiCredits: false) }
        DispatchQueue.main.asyncAfter(deadline: .now() + 12.0) { [weak self] in self?.enqueueSilentBillingSyncs(apiCredits: true) }
        billingSyncTimer = makeRecurringTimer(3600, tol: 300) { [weak self] in if let self, !self.isSuspended { self.enqueueSilentBillingSyncs(apiCredits: false) } }
        apiCreditSyncTimer = makeRecurringTimer(1800, tol: 180) { [weak self] in if let self, !self.isSuspended { self.enqueueSilentBillingSyncs(apiCredits: true) } }
    }

    private func makeRecurringTimer(_ interval: TimeInterval, tol: TimeInterval, block: @escaping () -> Void) -> Timer {
        let t = Timer.scheduledTimer(withTimeInterval: interval, repeats: true) { _ in block() }; t.tolerance = tol; return t
    }

    private func observeWorkspaceLifecycle() {
        let nc = NSWorkspace.shared.notificationCenter
        func on(_ name: NSNotification.Name, _ f: @escaping (AppDelegate) -> Void) {
            workspaceObservers.append(nc.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in if let self { f(self) } })
        }
        on(NSWorkspace.willSleepNotification) { $0.isSystemAsleep = true; $0.refreshAdaptivePolling() }
        on(NSWorkspace.screensDidSleepNotification) { $0.isScreenAsleep = true; $0.refreshAdaptivePolling() }
        on(NSWorkspace.sessionDidResignActiveNotification) { $0.isSessionLocked = true; $0.refreshAdaptivePolling() }
        on(NSWorkspace.screensDidWakeNotification) { $0.isScreenAsleep = false; $0.refreshAdaptivePolling(immediateIfStale: true); $0.drainPendingNotifications(); $0.pumpSilentSyncQueue() }
        on(NSWorkspace.sessionDidBecomeActiveNotification) { $0.isSessionLocked = false; $0.refreshAdaptivePolling(immediateIfStale: true); $0.drainPendingNotifications(); $0.pumpSilentSyncQueue() }
        on(NSWorkspace.didWakeNotification) { me in
            me.isSystemAsleep = false; me.isScreenAsleep = false; me.refreshAdaptivePolling(); me.reconnectWebView()
            me.backendQueue.async {
                me.lastBackendRestart = Date(); me.ensureBackendRunningLocked(); me.postRemoteEnsure()
                DispatchQueue.main.async {
                    me.store.refresh(forceBackend: false); me.store.refreshKeepAwakeSignals()
                    me.drainPendingNotifications(); me.reconnectWebView(); me.pumpSilentSyncQueue()
                }
            }
        }
    }

    private func desiredPollCadence() -> RadarStore.PollCadence {
        resolvedPollCadence(isSystemAsleep: isSystemAsleep, isScreenAsleep: isScreenAsleep, isSessionLocked: isSessionLocked,
                            isUIVisible: isUIVisible, isKeepAwakeNeeded: store.isKeepAwakeNeeded,
                            keepAwakeForBankedRedeem: store.isKeepAwakeForBankedRedeem,
                            hasArmedBankedRedeem: store.isArmedBankedRedeem)
    }

    private func refreshAdaptivePolling(immediateIfStale: Bool = false) {
        store.setPollingCadence(desiredPollCadence(), immediateIfStale: immediateIfStale)
        let target: TimeInterval = (isSystemAsleep || isSessionLocked) ? 0 : isScreenAsleep ? 15.0 : isUIVisible ? 3.0 : 5.0
        if target != notificationInterval {
            notificationInterval = target; notificationTimer?.invalidate(); notificationTimer = nil
            if target > 0 { notificationTimer = makeRecurringTimer(target, tol: target * 0.2) { [weak self] in self?.drainPendingNotifications() } }
        }
    }

    private func updateSleepAssertion(keepAwake: Bool) {
        if keepAwake {
            guard sleepAssertion == nil else { return }
            sleepAssertion = ProcessInfo.processInfo.beginActivity(options: [.idleSystemSleepDisabled],
                reason: "nocap active background task (remote gateway, live turn, or expiring banked reset)")
        } else if let a = sleepAssertion { ProcessInfo.processInfo.endActivity(a); sleepAssertion = nil }
    }

    private func postRemoteEnsure() {
        guard let req = NocapEndpoint.jsonRequest("remote/ensure", body: [:], timeout: 30) else { return }
        URLSession.shared.dataTask(with: req) { [weak self] _, _, _ in DispatchQueue.main.async { self?.store.fetchRemoteStatus() } }.resume()
    }

    private func reconnectWebView() {
        guard let wv = webView else { return }
        guard wv.url != nil else { webDelegate.loadDashboard(in: wv); return }
        wv.evaluateJavaScript("typeof window.__nocapReconnect === 'function' ? (window.__nocapReconnect(), true) : (window.dispatchEvent(new Event('online')), false)", completionHandler: nil)
    }

    // MARK: Serialized Silent & Interactive Billing Syncs

    private func syncKey(_ kind: BillingSyncController.Kind, _ accountId: String) -> String {
        switch kind { case .google: return "google:\(accountId)"; case .claude: return "claude:\(accountId)"; case .apiCredit: return "api:\(accountId)" }
    }

    private func startBillingSync(kind: BillingSyncController.Kind, accountId: String, email: String?, interactive: Bool) {
        let key = syncKey(kind, accountId)
        if let existing = activeSyncs[key] {
            guard interactive else { return }
            existing.onFinished = nil; existing.cancel(); activeSyncs.removeValue(forKey: key)
            if activeSilentSyncKey == key { activeSilentSyncKey = nil }
        }
        let acc = store.dashboard?.accounts.first { $0.id == accountId }
        let resolvedKind: BillingSyncController.Kind = {
            if case .claude(let org) = kind { return .claude(expectedOrgUuid: org ?? acc?.external_account_id) }
            return kind
        }()
        let controller = BillingSyncController(kind: resolvedKind, accountId: accountId, email: email ?? acc?.email, interactive: interactive)
        activeSyncs[key] = controller
        if !interactive { activeSilentSyncKey = key }

        controller.onFinished = { [weak self, weak controller] result in
            DispatchQueue.main.async {
                guard let self, let controller, self.activeSyncs[key] === controller else { return }
                self.activeSyncs.removeValue(forKey: key)
                if self.activeSilentSyncKey == key { self.activeSilentSyncKey = nil }
                var payload = result ?? ["status": "cancelled"]
                payload["account_id"] = accountId
                let matched = payload["status"] as? String == "matched" || ({ if case .google = kind { return result != nil }; return false })()
                if matched {
                    if case .apiCredit = kind {
                        var set = Set(UserDefaults.standard.stringArray(forKey: Self.apiCreditPairedKey) ?? [])
                        if set.insert(accountId).inserted { UserDefaults.standard.set(Array(set), forKey: Self.apiCreditPairedKey) }
                        self.lastSilentSync[key] = Date()
                    }
                    self.store.refresh(forceBackend: false)
                }
                let jsCb: String
                switch kind {
                case .google: jsCb = "__nocapOnGoogleBillingSynced"
                case .claude: jsCb = "__nocapOnClaudeBillingSynced"
                case .apiCredit:
                    jsCb = "__nocapOnApiCreditBalanceSynced"
                    payload.removeValue(forKey: "dashboard"); payload.removeValue(forKey: "status_snapshot")
                }
                if let data = try? JSONSerialization.data(withJSONObject: payload), let json = String(data: data, encoding: .utf8) {
                    self.webView?.evaluateJavaScript("typeof window.\(jsCb) === 'function' && window.\(jsCb)(\(json));", completionHandler: nil)
                }
                self.pumpSilentSyncQueue()
            }
        }
        controller.start()
    }

    private func enqueueSilentBillingSyncs(apiCredits: Bool) {
        guard let dash = store.dashboard else { return }
        let now = Date()
        let paired = Set(UserDefaults.standard.stringArray(forKey: Self.apiCreditPairedKey) ?? [])
        for acc in dash.accounts where acc.enabled {
            let job: SilentSyncJob?
            if apiCredits {
                let key = "api:\(acc.id)"
                guard paired.contains(acc.id), activeSyncs[key] == nil,
                      lastSilentSync[key].map({ now.timeIntervalSince($0) >= 25 * 60 }) ?? true else { continue }
                lastSilentSync[key] = now
                job = SilentSyncJob(kind: .apiCredit(provider: acc.provider), accountId: acc.id, email: acc.email)
            } else if acc.billing?.renewal_source != "manual" {
                let kind: BillingSyncController.Kind? = acc.provider == "antigravity" ? .google : acc.provider == "claude" ? .claude(expectedOrgUuid: acc.external_account_id) : nil
                guard let kind else { continue }
                let key = syncKey(kind, acc.id)
                guard activeSyncs[key] == nil, lastSilentSync[key].map({ now.timeIntervalSince($0) >= 12 * 3600 }) ?? true else { continue }
                lastSilentSync[key] = now
                job = SilentSyncJob(kind: kind, accountId: acc.id, email: acc.email)
            } else { job = nil }
            if let job, !silentSyncQueue.contains(where: { syncKey($0.kind, $0.accountId) == syncKey(job.kind, job.accountId) }) {
                silentSyncQueue.append(job)
            }
        }
        pumpSilentSyncQueue()
    }

    private func pumpSilentSyncQueue() {
        guard !isSuspended, activeSilentSyncKey == nil, !silentSyncQueue.isEmpty else { return }
        let next = silentSyncQueue.removeFirst()
        startBillingSync(kind: next.kind, accountId: next.accountId, email: next.email, interactive: false)
    }

    // MARK: Notifications & Native Session Jump

    private func setupNativeNotifications() {
        guard canUseUserNotifications else { return }
        let center = UNUserNotificationCenter.current(); center.delegate = self
        center.setNotificationCategories([
            UNNotificationCategory(identifier: "NOCAP_UPDATE", actions: [UNNotificationAction(identifier: "OPEN_UPDATE", title: "Open Update Settings", options: [.foreground])], intentIdentifiers: [], options: []),
            UNNotificationCategory(identifier: "NOCAP_SESSION", actions: [UNNotificationAction(identifier: "OPEN_IN_NOCAP", title: "nocap에서 보기", options: [.foreground])], intentIdentifiers: [], options: []),
            UNNotificationCategory(identifier: "NOCAP_FAILOVER", actions: [UNNotificationAction(identifier: "SWITCH_ACCOUNT", title: "전환 확인", options: [.foreground])], intentIdentifiers: [], options: [])
        ])
        center.requestAuthorization(options: [.alert, .sound, .badge]) { _, _ in }
    }

    private func drainPendingNotifications() {
        guard canUseUserNotifications, !isDrainingNotifications else { return }
        isDrainingNotifications = true
        let req = URLRequest(url: NocapEndpoint.api("notifications/drain"), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 2.0)
        URLSession.shared.dataTask(with: req) { [weak self] data, resp, _ in
            defer { DispatchQueue.main.async { self?.isDrainingNotifications = false } }
            guard let self, self.canUseUserNotifications, let http = resp as? HTTPURLResponse, http.statusCode == 200,
                  let data, data.count > 2, data != Self.emptyJSONArray,
                  let items = try? JSONDecoder().decode([TRPendingNotification].self, from: data), !items.isEmpty else { return }

            let center = UNUserNotificationCenter.current()
            let latestOpenSessions = items.last(where: { $0.action == "open_sessions" })?.id
            for item in items where item.action != "open_sessions" || item.id == latestOpenSessions {
                let c = UNMutableNotificationContent()
                c.title = nativeDisplayText(item.title); c.body = nativeDisplayText(item.body); c.sound = .default
                var info: [AnyHashable: Any] = ["action": item.action]
                if item.action == "open_session_chat", let t = item.session_target {
                    info["provider"] = t.provider; info["session_id"] = t.session_id
                    for (k, v) in [("resume_id", t.resume_id), ("cwd", t.cwd), ("bundle_id", t.bundle_id), ("deep_link_url", t.deep_link_url), ("claude_profile_dir", t.claude_profile_dir)] {
                        if let v, !v.isEmpty { info[k] = v }
                    }
                    c.categoryIdentifier = "NOCAP_SESSION"
                } else if item.action == "open_update" { c.categoryIdentifier = "NOCAP_UPDATE" }
                else if Self.switchAccountID(fromAction: item.action) != nil { c.categoryIdentifier = "NOCAP_FAILOVER" }
                c.userInfo = info
                center.add(UNNotificationRequest(identifier: item.id, content: c, trigger: nil), withCompletionHandler: nil)
            }
            DispatchQueue.main.async { self.store.refresh(forceBackend: false) }
        }.resume()
    }

    private func markNotificationHistoryRead(_ id: String) {
        guard !id.isEmpty, let body = try? JSONSerialization.data(withJSONObject: ["id": id]) else { return }
        var req = URLRequest(url: NocapEndpoint.api("notifications/history/read"), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 2.0)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = body
        URLSession.shared.dataTask(with: req) { [weak self] _, _, _ in
            DispatchQueue.main.async { self?.store.refresh(forceBackend: false) }
        }.resume()
    }

    func userNotificationCenter(_ c: UNUserNotificationCenter, willPresent n: UNNotification, withCompletionHandler h: @escaping (UNNotificationPresentationOptions) -> Void) { h([.banner, .sound]) }

    func userNotificationCenter(_ c: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler done: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        let notifId = response.notification.request.identifier
        markNotificationHistoryRead(notifId)
        let action = info["action"] as? String ?? "open_dashboard", aid = response.actionIdentifier
        let directJump = (action == "open_session_chat" && aid != "OPEN_IN_NOCAP")
        if directJump { suppressReopenUntil = Date().addingTimeInterval(1.5); pendingReopenWorkItem?.cancel(); pendingReopenWorkItem = nil }
        DispatchQueue.main.async { [weak self] in
            guard let self else { done(); return }
            if directJump {
                self.pendingReopenWorkItem?.cancel(); self.pendingReopenWorkItem = nil
                if self.mainWindow?.isVisible == true { self.mainWindow?.orderBack(nil) }
                self.openSessionChatInNativeApp(userInfo: info, completion: done)
            } else if aid == "OPEN_UPDATE" || action == "open_update" { self.enqueueWebAction(.settings("general", checkUpdate: true)); done() }
            else if let accId = Self.switchAccountID(fromAction: action) { self.enqueueWebAction(.switchAccount(accId)); done() }
            else if let tid = Self.threadID(fromAction: action) { self.enqueueWebAction(.openThread(tid)); done() }
            else if action == "open_sessions" || aid == "OPEN_IN_NOCAP" { self.enqueueWebAction(.sessions); done() }
            else { self.openDashboardWindow(); done() }
        }
    }

    private static let tidChars = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_.:")
    private static func threadID(fromAction a: String) -> String? {
        guard a.hasPrefix("open_thread:") else { return nil }
        let raw = a.dropFirst("open_thread:".count).trimmingCharacters(in: .whitespacesAndNewlines)
        return (!raw.isEmpty && raw.count <= 128 && raw.unicodeScalars.allSatisfy(tidChars.contains)) ? raw : nil
    }
    static func switchAccountID(fromAction a: String) -> String? {
        guard a.hasPrefix("switch_account:") else { return nil }
        var rest = String(a.dropFirst("switch_account:".count))
        if let idx = rest.firstIndex(of: ":") {
            let prefix = rest[..<idx]
            if prefix == "codex" || prefix == "claude" || prefix == "antigravity" {
                rest = String(rest[rest.index(after: idx)...])
            }
        }
        let raw = rest.trimmingCharacters(in: .whitespacesAndNewlines)
        return (!raw.isEmpty && raw.count <= 160 && raw.unicodeScalars.allSatisfy { !CharacterSet.controlCharacters.contains($0) }) ? raw : nil
    }

    private func enqueueWebAction(_ action: PendingWebAction) {
        pendingActions.append(action); webHookRetries = 0; openDashboardWindow(); runWebHook()
    }

    private func runWebHook() {
        guard let wv = webView, !wv.isLoading, let url = wv.url, NocapEndpoint.isLocalURL(url), let action = pendingActions.beginDelivery() else { return }
        wv.evaluateJavaScript(action.script) { [weak self] res, _ in
            guard let self else { return }
            if (res as? Bool) == true { self.webHookRetries = 0; self.pendingActions.finishDelivery(handled: true); self.runWebHook() }
            else if self.webHookRetries < 40 {
                self.webHookRetries += 1
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in self?.pendingActions.finishDelivery(handled: false); self?.runWebHook() }
            } else { self.webHookRetries = 0; self.pendingActions.finishDelivery(handled: true) }
        }
    }

    private static func extractCodexUUID(_ raw: String) -> String? {
        let s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if UUID(uuidString: s) != nil { return s.lowercased() }
        if s.count > 37 { let suf = String(s.suffix(36)); if UUID(uuidString: suf) != nil { return suf.lowercased() } }
        return nil
    }

    private func focusApps(bundleId: String? = nil, pid: pid_t? = nil) {
        func activate(_ app: NSRunningApplication) {
            if #available(macOS 14.0, *) { NSApp.yieldActivation(to: app); app.activate(options: [.activateAllWindows]) }
            else { app.activate(options: [.activateAllWindows, .activateIgnoringOtherApps]) }
        }
        func apply() {
            if let pid {
                guard let app = NSRunningApplication(processIdentifier: pid), !app.isTerminated else { return }
                if let b = bundleId, !b.isEmpty, app.bundleIdentifier != b { return }
                activate(app)
            } else if let b = bundleId, !b.isEmpty {
                NSRunningApplication.runningApplications(withBundleIdentifier: b).forEach(activate)
            }
            if mainWindow?.isVisible != true { NSApp.hide(nil) } else { mainWindow?.orderBack(nil) }
        }
        apply()
        pendingFocusWorkItems.forEach { $0.cancel() }; pendingFocusWorkItems.removeAll()
        for delay in [0.15, 0.42] {
            let w = DispatchWorkItem { apply() }; pendingFocusWorkItems.append(w)
            DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: w)
        }
    }

    private func openSessionChatInNativeApp(userInfo: [AnyHashable: Any], completion: @escaping () -> Void) {
        let provider = (userInfo["provider"] as? String ?? "").lowercased()
        guard !provider.isEmpty else { completion(); return }
        let defaults = ["codex": "com.openai.codex", "claude": "com.anthropic.claudefordesktop", "antigravity": "com.google.antigravity"]
        let bundleId = (userInfo["bundle_id"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? defaults[provider] ?? ""
        var deepLink = (userInfo["deep_link_url"] as? String).flatMap { $0.isEmpty ? nil : $0 }
        if deepLink == nil, provider == "codex", let u = Self.extractCodexUUID((userInfo["resume_id"] as? String) ?? (userInfo["session_id"] as? String) ?? "") {
            deepLink = "codex://threads/\(u)"
        }
        if provider != "claude", !bundleId.isEmpty, let appURL = NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundleId) {
            let cfg = NSWorkspace.OpenConfiguration(); cfg.activates = true
            let onOpen: (NSRunningApplication?, Error?) -> Void = { [weak self] _, err in
                DispatchQueue.main.async {
                    if err == nil { self?.focusApps(bundleId: bundleId); completion() }
                    else { self?.fallbackOpenViaBackend(provider: provider, userInfo: userInfo, bundleId: bundleId, completion: completion) }
                }
            }
            if let dl = deepLink, let u = URL(string: dl) { NSWorkspace.shared.open([u], withApplicationAt: appURL, configuration: cfg, completionHandler: onOpen); return }
            if provider == "antigravity" { NSWorkspace.shared.openApplication(at: appURL, configuration: cfg, completionHandler: onOpen); return }
        }
        fallbackOpenViaBackend(provider: provider, userInfo: userInfo, bundleId: bundleId, completion: completion)
    }

    private func fallbackOpenViaBackend(provider: String, userInfo: [AnyHashable: Any], bundleId: String, completion: @escaping () -> Void) {
        var payload: [String: Any] = ["provider": provider, "auto_paste": false, "auto_send": false]
        if let rid = (userInfo["resume_id"] as? String).flatMap({ $0.isEmpty ? nil : $0 }) ?? (userInfo["session_id"] as? String).flatMap({ $0.isEmpty ? nil : $0 }) { payload["resume_id"] = rid }
        if let cwd = userInfo["cwd"] as? String, !cwd.isEmpty { payload["cwd"] = cwd }
        guard let req = NocapEndpoint.jsonRequest("sessions/open", body: payload, timeout: 10) else { completion(); return }
        URLSession.shared.dataTask(with: req) { [weak self] data, resp, _ in
            let ok = (resp as? HTTPURLResponse).map { (200...299).contains($0.statusCode) } ?? false
            let json = ok ? data.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] } : nil
            let pid: pid_t? = (json?["ok"] as? Bool) == true ? (json?["target_pid"] as? NSNumber).map(\.int64Value).flatMap { $0 > 0 ? pid_t(exactly: $0) : nil } : nil
            DispatchQueue.main.async {
                if let pid { self?.focusApps(bundleId: bundleId.isEmpty ? nil : bundleId, pid: pid) }
                else if !bundleId.isEmpty && provider != "claude" { self?.focusApps(bundleId: bundleId) }
                completion()
            }
        }.resume()
    }

    // MARK: App Lifecycle, Menus & Windows

    func applicationDidBecomeActive(_ n: Notification) {
        syncAccessibilityStatus()
        if Date() < suppressReopenUntil {
            pendingReopenWorkItem?.cancel(); pendingReopenWorkItem = nil
            if mainWindow?.isVisible == true { mainWindow?.orderBack(nil) }
        }
    }

    private func syncAccessibilityStatus() {
        if let req = NocapEndpoint.jsonRequest("setup/app-ax", body: ["trusted": AXIsProcessTrusted()]) { URLSession.shared.dataTask(with: req).resume() }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        guard Date() >= suppressReopenUntil else { return false }
        pendingReopenWorkItem?.cancel()
        let w = DispatchWorkItem { [weak self] in guard let self else { return }; self.pendingReopenWorkItem = nil; if Date() >= self.suppressReopenUntil { self.openDashboardWindow() } }
        pendingReopenWorkItem = w; DispatchQueue.main.asyncAfter(deadline: .now() + 0.14, execute: w)
        return false
    }

    func applicationWillTerminate(_ n: Notification) {
        backendStateLock.lock(); isTerminating = true; let proc = backendProcess; backendProcess = nil; backendStateLock.unlock()
        [notificationTimer, billingSyncTimer, apiCreditSyncTimer].forEach { $0?.invalidate() }
        notificationTimer = nil; billingSyncTimer = nil; apiCreditSyncTimer = nil
        store.stopPolling()
        workspaceObservers.forEach { NSWorkspace.shared.notificationCenter.removeObserver($0) }; workspaceObservers.removeAll()
        updateSleepAssertion(keepAwake: false)
        webDelegate.stopVoice()
        ["nocapVoice", "nocapSync", "nocapGoogleBilling", "nocapClaudeBilling", "nocapApiCreditBalance"].forEach {
            webView?.configuration.userContentController.removeScriptMessageHandler(forName: $0)
        }
        silentSyncQueue.removeAll(); activeSilentSyncKey = nil
        activeSyncs.values.forEach { $0.onFinished = nil; $0.cancel() }; activeSyncs.removeAll()
        if let proc, proc.isRunning { proc.terminate() }
    }

    private func setupMainMenu() {
        func menu(_ title: String = "", _ rows: [(String?, Selector?, String, NSEvent.ModifierFlags?, Bool)]) -> NSMenuItem {
            let m = NSMenu(title: title)
            for (n, a, k, mods, hidden) in rows {
                guard let n else { m.addItem(.separator()); continue }
                let it = m.addItem(withTitle: n, action: a, keyEquivalent: k)
                if let mods { it.keyEquivalentModifierMask = mods }
                if hidden { it.isHidden = true; it.allowsKeyEquivalentWhenHidden = true }
            }
            let w = NSMenuItem(); w.submenu = m; return w
        }
        let sep: (String?, Selector?, String, NSEvent.ModifierFlags?, Bool) = (nil, nil, "", nil, false)
        func it(_ n: String, _ a: Selector, _ k: String = "", _ m: NSEvent.ModifierFlags? = nil, hidden: Bool = false) -> (String?, Selector?, String, NSEvent.ModifierFlags?, Bool) { (n, a, k, m, hidden) }
        let m = NSMenu()
        m.addItem(menu("", [it("About nocap", #selector(NSApplication.orderFrontStandardAboutPanel(_:))), it("Check for Updates…", #selector(checkForUpdatesFromMenu)), sep,
                        it("Settings…", #selector(openSettingsFromMenu), ","), sep, it("Hide nocap", #selector(NSApplication.hide(_:)), "h"),
                        it("Hide Others", #selector(NSApplication.hideOtherApplications(_:)), "h", [.command, .option]),
                        it("Show All", #selector(NSApplication.unhideAllApplications(_:))), sep, it("Quit nocap", #selector(NSApplication.terminate(_:)), "q")]))
        m.addItem(menu("Edit", [it("Undo", Selector(("undo:")), "z"), it("Redo", Selector(("redo:")), "z", [.command, .shift]), sep,
                                it("Cut", #selector(NSText.cut(_:)), "x"), it("Copy", #selector(NSText.copy(_:)), "c"),
                                it("Paste", #selector(NSText.paste(_:)), "v"), it("Select All", #selector(NSText.selectAll(_:)), "a")]))
        m.addItem(menu("View", [it("New Chat", #selector(newChatFromMenu), "n"), sep, it("Reload", #selector(reloadWebView), "r"), sep,
                                it("Actual Size", #selector(zoomActualSize), "0"), it("Zoom In", #selector(zoomIn), "+"),
                                it("Zoom In", #selector(zoomIn), "=", hidden: true), it("Zoom Out", #selector(zoomOut), "-"), sep,
                                it("Toggle Full Screen", #selector(NSWindow.toggleFullScreen(_:)), "f", [.control, .command])]))
        let win = menu("Window", [it("Close Window", #selector(NSWindow.performClose(_:)), "w"), it("Minimize", #selector(NSWindow.performMiniaturize(_:)), "m")])
        m.addItem(win); NSApp.mainMenu = m; NSApp.windowsMenu = win.submenu
    }

    @objc private func reloadWebView() { guard let wv = webView else { openDashboardWindow(); return }; if wv.url.map(NocapEndpoint.isLocalURL) != true { webDelegate.loadDashboard(in: wv) } else { wv.reload() } }
    @objc private func newChatFromMenu() { enqueueWebAction(.newChat) }
    @objc private func zoomIn() { setPageZoom((webView?.pageZoom ?? 1.0) * 1.1) }
    @objc private func zoomOut() { setPageZoom((webView?.pageZoom ?? 1.0) / 1.1) }
    @objc private func zoomActualSize() { setPageZoom(1.0) }
    @objc private func openSettingsFromMenu() { enqueueWebAction(.settings("general", checkUpdate: false)) }
    @objc private func checkForUpdatesFromMenu() { enqueueWebAction(.settings("general", checkUpdate: true)) }
    private func setPageZoom(_ z: CGFloat) { guard let wv = webView else { return }; let c = min(max(z, 0.5), 3.0); wv.pageZoom = c; UserDefaults.standard.set(Double(c), forKey: Self.pageZoomKey) }

    private func setupStatusBar() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        statusItem.button?.image = nil; statusItem.button?.title = "--%"
        statusItem.button?.font = .monospacedDigitSystemFont(ofSize: 12, weight: .semibold)
        statusItem.button?.action = #selector(togglePopover); statusItem.button?.target = self
        let pop = NSPopover(); pop.behavior = .transient; pop.contentSize = NSSize(width: 340, height: 360); pop.delegate = self; popover = pop
    }

    @objc private func togglePopover() {
        guard let button = statusItem.button else { return }
        if popover.isShown { popover.performClose(nil); return }
        if popover.contentViewController == nil {
            popover.contentViewController = NSHostingController(rootView: MenuBarPopoverView(
                store: store,
                onOpenWindow: { [weak self] in self?.popover.performClose(nil); self?.openDashboardWindow() },
                onOpenNotifications: { [weak self] in self?.popover.performClose(nil); self?.enqueueWebAction(.notifications) },
                onOpenSettings: { [weak self] in self?.popover.performClose(nil); self?.enqueueWebAction(.settings("general", checkUpdate: false)) },
                onOpenBrowser: { [weak self] in self?.popover.performClose(nil); NSWorkspace.shared.open(NocapEndpoint.base) },
                onOpenPairing: { [weak self] in self?.popover.performClose(nil); self?.enqueueWebAction(.pairing) },
                onQuit: { NSApp.terminate(nil) },
                onOpenThread: { [weak self] id in self?.popover.performClose(nil); self?.enqueueWebAction(.openThread(id)) }
            ))
        }
        store.refresh(forceBackend: false); store.fetchSetupStatus(); store.fetchUpdateStatus(); store.refreshKeepAwakeSignals()
        popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        NSApp.activate(ignoringOtherApps: true); refreshAdaptivePolling()
    }

    func popoverDidShow(_ n: Notification) { refreshAdaptivePolling() }
    func popoverDidClose(_ n: Notification) { refreshAdaptivePolling() }

    private func openDashboardWindow() {
        suppressReopenUntil = .distantPast; pendingReopenWorkItem?.cancel(); pendingReopenWorkItem = nil
        if let win = mainWindow {
            win.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps: true)
            if let wv = webView, wv.url.map(NocapEndpoint.isLocalURL) != true, !wv.isLoading { webDelegate.loadDashboard(in: wv) }
            refreshAdaptivePolling(immediateIfStale: true); return
        }
        let cfg = WKWebViewConfiguration()
        cfg.userContentController.addUserScript(WKUserScript(
            source: "window.__nocapNativeGoogleBilling=true;window.__nocapNativeClaudeBilling=true;window.__nocapNativeApiCreditBalance=true;window.__NOCAP_NATIVE_VOICE__=true;",
            injectionTime: .atDocumentStart, forMainFrameOnly: true
        ))
        cfg.userContentController.add(webDelegate.voiceMessageHandler, name: "nocapVoice")
        ["nocapSync", "nocapGoogleBilling", "nocapClaudeBilling", "nocapApiCreditBalance"].forEach { cfg.userContentController.add(webDelegate, name: $0) }
        webDelegate.checkBackend = { [weak self] done in
            guard let self else { done(.down); return }
            self.backendQueue.async { let h = self.probeBackendHealth(); DispatchQueue.main.async { done(h) } }
        }
        webDelegate.onDashboardFinished = { [weak self] in self?.runWebHook() }
        webDelegate.onSyncRequested = { [weak self] in self?.store.refresh(forceBackend: false); self?.store.refreshKeepAwakeSignals(); self?.drainPendingNotifications() }
        webDelegate.onBillingRequested = { [weak self] kind, id, em, inter in self?.startBillingSync(kind: kind, accountId: id, email: em, interactive: inter) }
        webDelegate.onBackendBroken = { [weak self] done in guard let self else { done(); return }; self.backendQueue.async { self.ensureBackendRunningLocked(); done() } }
        webDelegate.onBackendUnreachable = { [weak self] in
            guard let self, Date().timeIntervalSince(self.lastUnreachableRecovery) > 10 else { return }
            self.lastUnreachableRecovery = Date(); self.backendQueue.async { self.ensureBackendRunningLocked() }
        }

        let wv = WKWebView(frame: .zero, configuration: cfg); wv.navigationDelegate = webDelegate; wv.uiDelegate = webDelegate
        let zoom = UserDefaults.standard.double(forKey: Self.pageZoomKey); if zoom >= 0.5, zoom <= 3.0 { wv.pageZoom = CGFloat(zoom) }
        webDelegate.loadDashboard(in: wv); webView = wv

        let win = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1240, height: 820),
                           styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        win.minSize = NSSize(width: 780, height: 540); win.title = "nocap"; win.collectionBehavior.insert(.fullScreenPrimary)
        if !win.setFrameUsingName(Self.windowAutosave) { win.center() }
        win.setFrameAutosaveName(Self.windowAutosave); win.isReleasedWhenClosed = false; win.delegate = self; win.contentView = wv
        win.makeKeyAndOrderFront(nil); mainWindow = win; NSApp.activate(ignoringOtherApps: true); refreshAdaptivePolling()
    }

    func windowDidMiniaturize(_ n: Notification) { refreshAdaptivePolling() }
    func windowDidDeminiaturize(_ n: Notification) { refreshAdaptivePolling(immediateIfStale: true) }
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        activeSyncs.values.forEach { $0.cancel() }; webDelegate.stopVoice(); sender.orderOut(nil); refreshAdaptivePolling(); return false
    }

    // MARK: Backend Supervision (background queue only)

    private func terminateDuplicateInstances() -> Bool {
        let myPid = ProcessInfo.processInfo.processIdentifier, bid = Bundle.main.bundleIdentifier ?? "local.nocap.app"
        let others = NSRunningApplication.runningApplications(withBundleIdentifier: bid).filter { $0.processIdentifier != myPid }
        others.forEach { $0.terminate() }
        return !others.isEmpty
    }

    private func shouldAbortBackendWork() -> Bool { backendStateLock.lock(); defer { backendStateLock.unlock() }; return isTerminating }

    private func syncGet(_ url: URL, timeout: TimeInterval) -> (status: Int, data: Data?, refused: Bool) {
        let lock = NSLock(), sem = DispatchSemaphore(value: 0)
        var status = 0, outData: Data?, refused = false
        let task = URLSession.shared.dataTask(with: URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)) { data, resp, err in
            lock.lock()
            if let http = resp as? HTTPURLResponse { status = NocapEndpoint.matches(http.url, requested: url) ? http.statusCode : -1 }
            outData = data
            if let e = err as NSError?, e.domain == NSURLErrorDomain, e.code == NSURLErrorCannotConnectToHost { refused = true }
            lock.unlock(); sem.signal()
        }
        task.resume()
        if sem.wait(timeout: .now() + timeout + 0.2) == .timedOut { task.cancel() }
        lock.lock(); defer { lock.unlock() }; return (status, outData, refused)
    }

    private func probeBackendHealth(timeout: TimeInterval = 0.6) -> BackendHealth {
        let h = syncGet(NocapEndpoint.api("health"), timeout: timeout)
        guard h.status == 200 else { return h.status != 0 ? .portConflict : h.refused ? .down : .stale(pid: nil) }
        guard let data = h.data, let status = NocapHealth.verified(data) else { return .portConflict }
        if status.ui_ok == false { return .stale(pid: status.pid) }
        if let exp = cachedBundleVersion, !exp.isEmpty, status.version != exp { return .stale(pid: status.pid) }
        let root = syncGet(NocapEndpoint.base, timeout: timeout)
        return (root.status == 200 && (root.data?.count ?? 0) > 50) ? .ready : .stale(pid: status.pid)
    }

    private func terminateBundledServer(_ pid: pid_t) -> Bool {
        guard pid > 1, let res = Bundle.main.resourceURL else { return false }
        var path = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        guard proc_pidpath(pid, &path, UInt32(path.count)) > 0 else { return false }
        return URL(fileURLWithPath: String(cString: path)).resolvingSymlinksInPath().path == res.appendingPathComponent("nocap-server").resolvingSymlinksInPath().path
            && kill(pid, SIGTERM) == 0
    }

    private func confirmBackendStaleLocked() -> BackendHealth {
        let started = Date(); var failures = 1
        while !shouldAbortBackendWork() {
            Thread.sleep(forTimeInterval: 1.5)
            if shouldAbortBackendWork() { return .down }
            let h = probeBackendHealth(timeout: 2.0)
            if case .stale = h { failures += 1; if failures >= 3, Date().timeIntervalSince(started) >= 3.0 { return h } }
            else { return h }
        }
        return .down
    }

    private func ensureBackendRunningLocked() {
        guard !shouldAbortBackendWork() else { return }
        var health = probeBackendHealth(timeout: 0.5)
        if case .stale = health { health = confirmBackendStaleLocked() }
        guard !shouldAbortBackendWork() else { return }
        switch health {
        case .ready, .portConflict: return
        case .stale(let pid):
            backendStateLock.lock(); let cur = backendProcess; let updating = isUpdateInProgress; backendStateLock.unlock()
            if updating { return }
            let upd = syncGet(NocapEndpoint.api("update/status"), timeout: 1.0)
            if upd.status == 200, let d = upd.data, let s = try? JSONDecoder().decode(TRUpdateStatus.self, from: d), s.updating { return }
            if let proc = cur, proc.isRunning {
                proc.terminate()
                for _ in 0..<15 where proc.isRunning && !shouldAbortBackendWork() { Thread.sleep(forTimeInterval: 0.1) }
                if proc.isRunning { kill(proc.processIdentifier, SIGKILL); proc.waitUntilExit() }
            } else {
                guard let pid, terminateBundledServer(pid) else { return }
                for _ in 0..<30 where !shouldAbortBackendWork() && probeBackendHealth(timeout: 0.2) != .down { Thread.sleep(forTimeInterval: 0.1) }
            }
            guard !shouldAbortBackendWork(), probeBackendHealth() == .down else { return }
        case .down: break
        }
        guard let resDir = Bundle.main.resourceURL else { return }
        let bin = resDir.appendingPathComponent("nocap-server")
        guard FileManager.default.isExecutableFile(atPath: bin.path) else { return }

        let proc = Process(); proc.executableURL = bin; proc.currentDirectoryURL = resDir; proc.standardInput = FileHandle.nullDevice
        var env = ProcessInfo.processInfo.environment
        env["NOCAP_PARENT_PID"] = String(ProcessInfo.processInfo.processIdentifier)
        if AXIsProcessTrusted() { env["NOCAP_PARENT_AX"] = "1" }
        proc.environment = env
        proc.terminationHandler = { [weak self] finished in
            guard let self else { return }
            self.backendStateLock.lock(); if self.backendProcess === finished { self.backendProcess = nil }; self.backendStateLock.unlock()
        }
        backendStateLock.lock(); let previous = backendProcess; backendStateLock.unlock()
        do { try proc.run() } catch { return }
        backendStateLock.lock(); backendProcess = proc; backendStateLock.unlock()

        for _ in 0..<30 where !shouldAbortBackendWork() {
            if !proc.isRunning {
                backendStateLock.lock(); if backendProcess === proc { backendProcess = previous?.isRunning == true ? previous : nil }; backendStateLock.unlock()
                return
            }
            if probeBackendHealth(timeout: 0.2) == .ready { return }
            Thread.sleep(forTimeInterval: 0.1)
        }
    }
}

#if NOCAP_SHELL_TESTS
private func testNativeShell() throws {
    let valid = #"{"app":"nocap","ok":true,"pid":42}"#
    precondition(NocapHealth.verified(Data(valid.utf8))?.pid == 42)
    for bad in ["<html></html>", "[]", #"{"ok":true}"#, valid.replacingOccurrences(of: "nocap", with: "other"),
                valid.replacingOccurrences(of: "true", with: "1"), valid.replacingOccurrences(of: "true", with: "false"),
                valid.replacingOccurrences(of: "42", with: "true"), valid.replacingOccurrences(of: "42", with: #""42""#),
                valid.replacingOccurrences(of: "42", with: "0")] {
        precondition(NocapHealth.verified(Data(bad.utf8)) == nil)
    }
    let label = "Account alice+test@example.org"
    precondition(nativeDisplayText(label, maskEmails: true) == "Account a***@example.org" && nativeDisplayText(label, maskEmails: false) == label)

    var activity = PollSequence(), remote = PollSequence()
    let idle = activity.next(), remoteID = remote.next(), active = activity.next()
    precondition(idle != activity.current && active == activity.current && remoteID == remote.current)

    let cache = ConditionalFetchCache(), url = NocapEndpoint.api("setup/status"), body = Data(#"{"launch_at_login":true}"#.utf8)
    let r200 = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: ["ETag": "\"v1\""])!
    let r304 = HTTPURLResponse(url: url, statusCode: 304, httpVersion: nil, headerFields: nil)!
    if case .updated(let s) = cache.process(TRSetupStatus.self, key: "setup", data: body, response: r200, error: nil) { precondition(s.launch_at_login) } else { preconditionFailure() }
    var req = URLRequest(url: url); cache.applyHeaders(for: "setup", to: &req); precondition(req.value(forHTTPHeaderField: "If-None-Match") == "\"v1\"")
    guard case .unchanged = cache.process(TRSetupStatus.self, key: "setup", data: body, response: r200, error: nil) else { preconditionFailure() }
    guard case .unchanged = cache.process(TRSetupStatus.self, key: "setup", data: nil, response: r304, error: nil) else { preconditionFailure() }
    precondition(NocapEndpoint.pathSegment("acct/1?x=2") == "acct%2F1%3Fx%3D2")
    precondition(NocapEndpoint.base.absoluteString == "http://127.0.0.1:4747/")
    precondition(NocapEndpoint.matches(URL(string: "http://127.0.0.1:4747/"), requested: URL(string: "http://127.0.0.1:4747")!))
    precondition(NocapEndpoint.matches(URL(string: "http://127.0.0.1:4747/api/health"), requested: NocapEndpoint.api("health")))
    precondition(!NocapEndpoint.matches(URL(string: "http://127.0.0.1:4747/other"), requested: NocapEndpoint.base))
    precondition(!NocapEndpoint.matches(URL(string: "http://127.0.0.1:4748/"), requested: NocapEndpoint.base))
    precondition(!NocapEndpoint.matches(nil, requested: NocapEndpoint.base))

    var actions = WebActionQueue(); actions.append(.openThread("fixture")); actions.append(.newChat)
    for _ in 0..<30 {
        guard case .openThread("fixture")? = actions.beginDelivery() else { preconditionFailure() }
        precondition(actions.beginDelivery() == nil); actions.finishDelivery(handled: false)
    }
    guard case .openThread("fixture")? = actions.beginDelivery() else { preconditionFailure() }; actions.finishDelivery(handled: true)
    guard case .newChat? = actions.beginDelivery() else { preconditionFailure() }; actions.finishDelivery(handled: true)
    precondition(actions.beginDelivery() == nil)
    precondition(AppDelegate.switchAccountID(fromAction: "switch_account:claude:claude-bak") == "claude-bak")
    precondition(AppDelegate.switchAccountID(fromAction: "switch_account:codex:acc-1") == "acc-1")
    precondition(AppDelegate.switchAccountID(fromAction: "switch_account:") == nil)
    precondition(AppDelegate.switchAccountID(fromAction: "open_dashboard") == nil)
    precondition(PendingWebAction.switchAccount("claude-bak").script.contains("__nocapSwitchAccount"))

    let fm = FileManager.default, dir = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try fm.createDirectory(at: dir, withIntermediateDirectories: false); defer { try? fm.removeItem(at: dir) }
    let fileURL = dir.appendingPathComponent("export.md"), orig = Data("original".utf8), upd = Data("updated".utf8)
    let first = ExportDestination(fileURL); try orig.write(to: first.tempURL); try first.publish()
    let cancel = ExportDestination(fileURL); try upd.write(to: cancel.tempURL); cancel.discard()
    let preserved = try Data(contentsOf: fileURL)
    precondition(preserved == orig && !fm.fileExists(atPath: cancel.tempURL.path))
    let done = ExportDestination(fileURL); try upd.write(to: done.tempURL); try done.publish()
    let replaced = try Data(contentsOf: fileURL)
    precondition(replaced == upd && !fm.fileExists(atPath: done.tempURL.path))

    let arDashJSON = #"{"recommendations":[],"accounts":[],"keep_awake_for_banked_redeem":true,"auto_redeem_status":{"armed_count":2,"keep_awake_active":true,"next_account_label":"alice@example.com","next_provider":"claude","next_trigger_at":"2026-12-10T10:30:00Z"}}"#
    let arDash = try JSONDecoder().decode(TRDashboard.self, from: Data(arDashJSON.utf8))
    let nowRef = parseISO8601Date("2026-12-10T10:00:00Z")!
    let copy = autoRedeemPopoverCopy(arDash, now: nowRef, maskEmails: true)!
    precondition(copy.keepAwake && copy.title.contains("×2") && copy.title.contains("30m") && copy.title.contains("a***@example.com") && copy.detail.contains("lid-close"))
    let emptyDash = try JSONDecoder().decode(TRDashboard.self, from: Data(#"{"recommendations":[],"accounts":[]}"#.utf8))
    precondition(autoRedeemPopoverCopy(emptyDash, now: nowRef) == nil)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false, isUIVisible: false, isKeepAwakeNeeded: true, keepAwakeForBankedRedeem: true).interval == 60)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: false, isSessionLocked: true, isUIVisible: false, isKeepAwakeNeeded: true, keepAwakeForBankedRedeem: true).interval == 60)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false, isUIVisible: false, isKeepAwakeNeeded: true, keepAwakeForBankedRedeem: false).interval == 120)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false, isUIVisible: false, isKeepAwakeNeeded: false, keepAwakeForBankedRedeem: false, hasArmedBankedRedeem: true).interval == 120)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: false, isSessionLocked: true, isUIVisible: false, isKeepAwakeNeeded: false, keepAwakeForBankedRedeem: false, hasArmedBankedRedeem: true).interval == 120)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false, isUIVisible: false, isKeepAwakeNeeded: false, keepAwakeForBankedRedeem: false, hasArmedBankedRedeem: false).interval == nil)
}
try testNativeShell()
#else
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = AppDelegate()
app.delegate = delegate
app.run()
#endif
