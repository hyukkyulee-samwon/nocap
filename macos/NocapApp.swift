import AppKit
import ApplicationServices
@preconcurrency import AVFoundation
import CryptoKit
import Network
import os
@preconcurrency import Speech
import SwiftUI
import UserNotifications
import WebKit

// MARK: - API Models & Helpers

struct TRNotificationSessionTarget: Decodable { let provider, session_id: String; let resume_id, cwd, bundle_id, deep_link_url, claude_profile_dir: String? }
// In-app navigation needs only identifiers. Keep native app launch details
// (project folders, profile paths and deep links) out of the WebKit bridge.
struct TRWebSessionTarget: Encodable, Equatable {
    let provider, session_id: String
    let resume_id: String?

    init?(provider: String, sessionID: String, resumeID: String?) {
        let allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_.:")
        func validID(_ id: String) -> Bool {
            !id.isEmpty && id.count <= 128 && id != "." && id != ".." && id.unicodeScalars.allSatisfy(allowed.contains)
        }
        guard ["codex", "claude", "antigravity"].contains(provider), validID(sessionID) else { return nil }
        self.provider = provider
        session_id = sessionID
        resume_id = resumeID.flatMap { validID($0) ? $0 : nil }
    }
}
struct TRLiveNotification: Encodable {
    let id, title, body, action: String
    let created_at_ms: String?
    let session_target: TRWebSessionTarget?
}
struct TRPendingNotification: Decodable {
    struct ResetNotice: Decodable { let id: String; let outcome: Bool }
    let id, title, body, action: String
    let created_at_ms: Int64?
    let session_target: TRNotificationSessionTarget?
    let reset: ResetNotice?

    var isBotAction: Bool {
        action == "open_bots"
            || action == "bot_needs_you" || action.hasPrefix("bot_needs_you:")
            || action == "bot_run_done" || action.hasPrefix("bot_run_done:")
    }

    var completionKeys: [String] {
        guard title.hasPrefix("✅") || title == "세션 리마인더" else { return [] }
        if action.hasPrefix("open_thread:") { return ["live:" + action.dropFirst("open_thread:".count)] }
        guard action == "open_session_chat", let target = session_target else { return [] }
        return [target.session_id, target.resume_id].compactMap { id in
            guard let id, !id.isEmpty else { return nil }
            return target.provider + ":" + id
        }
    }

    var isChatAction: Bool { action == "open_session_chat" || action == "open_sessions" || action.hasPrefix("open_thread:") }

    private var legacyNoSpare: Bool {
        action == "open_dashboard" && (body == "No backup account is available after checking quota." || body == "쿼터를 확인한 결과 전환할 수 있는 예비 계정이 없습니다.")
    }
    var isAutomaticSwitch: Bool {
        action == "open_account_switching" || legacyNoSpare || (action == "open_dashboard" &&
            (title.contains("계정 자동 전환") || title.contains("Automatic account switching") || title.contains("자동 페일오버")))
    }
    var switchProvider: String? {
        guard isAutomaticSwitch || action.hasPrefix("switch_account:") else { return nil }
        if let provider = MixerChannel.allCases.first(where: { action.hasPrefix("switch_account:\($0.rawValue):") }) {
            return provider.rawValue
        }
        let service = title.lowercased().prefix { $0 != "·" }
        return MixerChannel.allCases.first { service.contains($0.rawValue) }?.rawValue
    }
    static func currentNotices(_ items: [Self]) -> [Self] {
        var automatic = Set<String>()
        return items.reversed().filter { item in
            guard let provider = item.switchProvider else { return true }
            if item.isAutomaticSwitch { automatic.insert(provider); return true }
            return !automatic.contains(provider)
        }.reversed()
    }

    /// The popover hides chat, bot and account names in privacy mode, so a notification must not spell them out either.
    func displayText(privacyMode: Bool, accounts: [TRAccount]?) -> (title: String, body: String) {
        if legacyNoSpare || (isAutomaticSwitch && title.contains("자동 페일오버")) {
            return (t("계정 자동 전환", "Automatic account switching"), legacyNoSpare
                ? t("한도가 충분히 남은 다른 계정이 없어요.", "No other account has enough quota left.")
                : t("계정을 바꿨어요.", "Account switched."))
        }
        if action.hasPrefix("switch_account:") && title.contains("수동 전환 가능") {
            return (t("계정 전환 제안", "Suggested account switch"), t("클릭해서 확인하세요.", "Click to open."))
        }
        guard privacyMode else { return (title, body) }
        if isAutomaticSwitch || action.hasPrefix("switch_account:") {
            let note = body.split(maxSplits: 1, omittingEmptySubsequences: false, whereSeparator: \.isNewline).dropFirst().first
            return (title, note.map(String.init) ?? t("클릭해서 확인하세요.", "Click to open."))
        }
        if isBotAction || isChatAction {
            // The title reads "<event> · <project or bot>"; the body is the opening prompt, a command or a run summary.
            return (title.components(separatedBy: " · ")[0], body.isEmpty ? "" : t("클릭해서 확인하세요.", "Click to open."))
        }
        // The first notification drain can finish before the dashboard supplies account names.
        if accounts == nil && action != "open_update" {
            return ("nocap", t("클릭해서 확인하세요.", "Click to open."))
        }
        let labels = (accounts ?? []).map { (label: $0.label, provider: $0.provider) }
        return (maskedAccountText(labels, title), maskedAccountText(labels, body))
    }

    // Match the pending queue's provider, account and credit before dropping a deferred reminder.
    func supersedesResetReminder(_ reminder: TRPendingNotification) -> Bool {
        guard let reset, reset.outcome, let pending = reminder.reset else { return false }
        return !pending.outcome && pending.id == reset.id
    }

    var threadIdentifier: String {
        if action == "open_update" || isAutomaticSwitch || action.hasPrefix("switch_account:") { return "nocap.system" }
        if isBotAction { return "nocap.bots" }
        if title.contains("리셋권") { return "nocap.auto_redeem" }
        if isChatAction { return "nocap.session" }
        return "nocap.quota"
    }
}
struct TRServiceStatus: Decodable, Identifiable { var id: String { name }; let provider, name, indicator, description, url: String }
struct TRAutoRedeemStatus: Decodable {
    let armed_count: Int; let keep_awake_active: Bool
    let next_credit_label, next_account_label, next_provider, next_expires_at, next_trigger_at, next_skip_reason: String?
    let next_usable_now, next_has_usage: Bool?
    let last_attempt_at, last_attempt_outcome, last_attempt_error: String?
    let last_attempt_provider, last_attempt_account_label, last_attempt_credit_label, last_attempt_detail: String?
}
struct TRSwitchSettings: Decodable {
    let enabled, antigravity: Bool
    let threshold_percent: Int?
}
struct TRDashboard: Decodable {
    let recommendations: [TRRec]; let accounts: [TRAccount]
    let auto_failover: TRSwitchSettings?
    var poolThreshold: Int {
        guard let settings = auto_failover, settings.enabled && settings.antigravity else { return 1 }
        return settings.threshold_percent ?? 1
    }
    let account_store_unavailable: Bool?
    let menu_bar_mode: String?; let service_status: [TRServiceStatus]?
    let keep_awake_for_banked_redeem: Bool?; let auto_redeem_status: TRAutoRedeemStatus?
    let unread_notifications_count: Int?
    let bots_active_runs, bots_pending_needs_you: Int?
}
struct TRNeedsYouItem: Decodable, Identifiable, Equatable {
    let id: String
    let bot_id, bot_name, run_id, provider, status, title, summary, worktree_branch, expires_at: String?

    var isPending: Bool {
        let s = status?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? "pending"
        return s.isEmpty || s == "pending"
    }
    var normalizedProvider: String { provider?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() ?? "" }
    var providerCode: String { MixerChannel(rawValue: normalizedProvider)?.code ?? "BOT" }

    func displayTitle(privacyMode: Bool) -> String {
        if privacyMode { return t("\(providerCode) 확인 필요", "\(providerCode) Needs You") }
        let bot = bot_name?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let rawTitle = title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let combined: String = if !bot.isEmpty && !rawTitle.isEmpty && bot != rawTitle {
            "\(bot) · \(rawTitle)"
        } else if !rawTitle.isEmpty {
            rawTitle
        } else if !bot.isEmpty {
            bot
        } else {
            t("봇 작업 확인 필요", "Bot decision needed")
        }
        return maskedEmails(combined)
    }
}
struct TRBotSpecSummary: Decodable { let enabled: Bool? }
struct TRBotSummary: Decodable {
    let spec: TRBotSpecSummary?
    let next_run_at: String?
    var isScheduled: Bool { spec?.enabled != false && next_run_at != nil }
}
struct TRBotsListResponse: Decodable {
    let bots: [TRBotSummary]?
    let active_run_count, pending_needs_you_count: Int?
    let pending_items: [TRNeedsYouItem]?
}
struct TRNeedsYouListResponse: Decodable {
    let items: [TRNeedsYouItem]?
    let pending_count: Int?
}
struct TRRec: Decodable, Identifiable {
    var id: String { account_id }
    let account_id, provider, label, tier_label, headline: String
    let weekly_remaining, protected_pct, eligible_remaining_pct: Double?
    var isEligible: Bool { (eligible_remaining_pct ?? 100) > 0 }
}
struct TRBillingInfo: Decodable { let plan_name, renewal_source: String? }
struct TRTokenEstimate: Decodable { let tier_label: String; let weekly_capacity_tokens: UInt64; let remaining_weekly_tokens: UInt64? }
struct TRBanked: Decodable { let id: String }
struct TRSetupStatus: Decodable { let launch_at_login: Bool }
struct TRUpdateStatus: Decodable {
    let latest_version, latest_commit, update_kind, last_error, progress, install_mode: String?
    let update_available, updating: Bool
    // A server from the preceding build can outlive the app during an active turn.
    var availableForInstall: Bool {
        update_available && !(install_mode == "app_bundle" && update_kind == "commit")
    }
    var versionLabel: String? { update_kind == "commit" ? latest_commit : latest_version.map { "v\($0)" } }
}
struct TRRemoteDevice: Decodable { let device_id: String; let last_seen_at: String?; let connected: Bool? }
struct TRRemoteStatus: Decodable {
    let enabled, listening: Bool; let port: Int?
    let alternate_endpoints: [String]?; let desired_enabled: Bool?
    let bind_address, tailscale_ip, tailscale_dns, tunnel_mode, last_error: String?
    let cloudflared_installed: Bool?; let tailscale_https_enabled: Bool?; let devices: [TRRemoteDevice]?

    var preferredRoute: (bindAddress: String, tunnel: String)? {
        if let dns = tailscale_dns?.trimmingCharacters(in: .whitespacesAndNewlines), !dns.isEmpty,
           tailscale_https_enabled ?? true {
            return ("127.0.0.1", "tailscale_serve")
        }
        if cloudflared_installed == true { return ("127.0.0.1", "cloudflare") }
        if let ip = tailscale_ip?.trimmingCharacters(in: .whitespacesAndNewlines), !ip.isEmpty {
            return (ip, "none")
        }
        return nil
    }
}
struct TRThreadActivity: Decodable {
    let thread_id: String
    let provider, title, status, active_turn_id, interrupted_reason, last_error: String?
    let pending_approval_count: Int?
    var isActive: Bool { !(active_turn_id ?? "").isEmpty || status == "running" || status == "stopping" || status == "needs_approval" }
    var approvalCount: Int { pending_approval_count ?? (status == "needs_approval" ? 1 : 0) }
    fileprivate var resolvedInterruptedReason: String? {
        guard !isActive, approvalCount == 0 else { return nil }
        if let reason = interrupted_reason?.trimmingCharacters(in: .whitespacesAndNewlines), !reason.isEmpty {
            return reason
        }
        if let err = last_error?.trimmingCharacters(in: .whitespacesAndNewlines),
           err == "interrupted_by_restart" || err == "transport_closed" {
            return err
        }
        return nil
    }
    var isInterrupted: Bool { resolvedInterruptedReason != nil }
}

struct PendingApprovalThread: Identifiable, Equatable {
    let id, provider: String
    private let name: String
    var title: String { name.isEmpty ? t("제목 없는 대화", "Untitled thread") : name }
    let count: Int

    init?(_ thread: TRThreadActivity) {
        guard thread.approvalCount > 0, !thread.thread_id.isEmpty else { return nil }
        id = thread.thread_id
        provider = thread.provider?.lowercased() ?? ""
        name = thread.title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        count = thread.approvalCount
    }
}

struct InterruptedThread: Identifiable, Equatable {
    let id, provider, reason: String
    private let name: String
    var title: String { name.isEmpty ? t("제목 없는 대화", "Untitled thread") : name }

    var reasonLabel: String {
        switch reason {
        case "interrupted_by_restart": t("재시작", "Restart")
        case "transport_closed": t("연결 끊김", "Disconnected")
        default: t("중단됨", "Interrupted")
        }
    }

    init?(_ thread: TRThreadActivity) {
        guard let reason = thread.resolvedInterruptedReason, !thread.thread_id.isEmpty else { return nil }
        id = thread.thread_id
        provider = thread.provider?.lowercased() ?? ""
        name = thread.title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        self.reason = reason
    }
}

struct TRWindow: Decodable {
    let id: String?; let label: String; let remaining_percent: Double?; let window_seconds: UInt64?; let resets_at: String?
    // Classified once while decoding off the main thread; status item and popover renders read these repeatedly.
    let isSevenDayWindow, isScopedSecondaryWindow, has5hShape, hasWeeklyCadence: Bool
    let pool: String?
    private static let scoped = ["spark", "fable", "overage_included", "sonnet", "opus", "haiku", "oauth apps", "oauth_apps", "cowork"]
    private enum CodingKeys: String, CodingKey { case id, label, remaining_percent, window_seconds, resets_at }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let rawID = try c.decodeIfPresent(String.self, forKey: .id)
        let rawLabel = try c.decode(String.self, forKey: .label)
        let seconds = try c.decodeIfPresent(UInt64.self, forKey: .window_seconds)
        id = rawID
        label = rawLabel
        remaining_percent = try c.decodeIfPresent(Double.self, forKey: .remaining_percent)
        window_seconds = seconds
        resets_at = try c.decodeIfPresent(String.self, forKey: .resets_at)

        let k = rawID?.lowercased() ?? "", n = rawLabel.lowercased()
        let sevenDay = k == "seven_day"
        let text = k + " " + n
        pool = text.contains("gemini") ? "Gemini" :
            (["claude", "3p", "opus", "sonnet", "haiku", "fable"].contains(where: text.contains) ? "Claude" : nil)
        let scopedSecondary = k.hasPrefix("claude-limit-") || k.hasPrefix("codex-add-") || Self.scoped.contains(where: text.contains)
        isSevenDayWindow = sevenDay
        isScopedSecondaryWindow = scopedSecondary
        has5hShape = k == "five_hour" || (seconds.map { $0 <= 21_600 } ?? false) || n.contains("5h") || n.contains("session")
        hasWeeklyCadence = sevenDay || (seconds.map { $0 >= 86_400 } ?? false) || n.contains("weekly") || n.contains("7d")
    }

    var isPrimary5hWindow: Bool { !isScopedSecondaryWindow && has5hShape }
    var isProvider5hWindow: Bool { isPrimary5hWindow && id != "manual-session" }
    var isAggregateWeeklyWindow: Bool { !isScopedSecondaryWindow && !isPrimary5hWindow && hasWeeklyCadence }
    func isResetElapsed(at now: Date) -> Bool {
        guard let dt = parseISO8601Date(resets_at) else { return false }
        return dt <= now
    }
    func effectiveRemainingPercent(at now: Date) -> Double? {
        isResetElapsed(at: now) ? 100.0 : remaining_percent
    }
    func displayedRemaining(at now: Date) -> Double? {
        guard let p = remaining_percent, (0...100).contains(p), p >= 99 || !isResetElapsed(at: now) else { return nil }
        return p
    }
}

private func quotaNumber(_ raw: Double) -> String {
    raw > 0 && raw < 1 ? "<1" : String(Int(raw.clamped(to: 0...100).rounded()))
}

struct TRAccount: Decodable, Identifiable {
    let id, provider, label: String; let email, plan, session_5h_mode, external_account_id: String?
    let enabled: Bool; let is_active_local, has_credentials: Bool?; let earliest_banked_expiry_hours: Double?
    let billing: TRBillingInfo?; let token_estimate: TRTokenEstimate; let windows: [TRWindow]; let banked_resets: [TRBanked]

    func primaryWindows(at now: Date, threshold: Int) -> (session: TRWindow?, weekly: TRWindow?) {
        if provider == "antigravity" {
            func tightest(_ candidates: [TRWindow]) -> TRWindow? {
                candidates.min { ($0.displayedRemaining(at: now) ?? 101) < ($1.displayedRemaining(at: now) ?? 101) }
            }
            var best: (session: TRWindow?, weekly: TRWindow?)?
            var bestRank = Int.max
            for name in ["Gemini", "Claude"] {
                let family = windows.filter { $0.pool == name && !$0.label.lowercased().contains("extra usage") }
                let session = isWeeklyOnly ? nil : tightest(family.filter(\.has5hShape))
                    ?? tightest(family.filter { !$0.hasWeeklyCadence && $0.window_seconds == nil })
                let weekly = tightest(family.filter { !$0.has5hShape && $0.hasWeeklyCadence })
                let pair = [session, weekly].compactMap { $0 }
                guard !pair.isEmpty else { continue }
                let known = pair.compactMap { $0.displayedRemaining(at: now) }
                let low = known.min().map { $0 > 0 ? max(1, Int($0.rounded())) : 0 }
                // Prefer known room, then unknown. If both pools are low, use the less depleted one.
                let rank = low.flatMap { $0 <= threshold ? 2 + threshold - $0 : nil } ?? (known.count == pair.count ? 0 : 1)
                if rank < bestRank { bestRank = rank; best = (session, weekly) }
            }
            if let best { return best }
        }
        let weekly = windows.first { $0.isSevenDayWindow && $0.isAggregateWeeklyWindow } ?? windows.first(where: \.isAggregateWeeklyWindow)
        let session = windows.first(where: \.isProvider5hWindow) ?? windows.first(where: \.isPrimary5hWindow)
        return (isWeeklyOnly ? nil : session, weekly)
    }
    var isWeeklyOnly: Bool {
        if let mode = session_5h_mode { return mode == "weekly_only" }
        if windows.contains(where: \.isProvider5hWindow) { return false }
        if provider == "claude" { return [plan, billing?.plan_name, token_estimate.tier_label].contains { $0?.lowercased().contains("ultra") == true } }
        return provider == "codex" && windows.contains(where: \.isAggregateWeeklyWindow)
    }

    var canSwitch: Bool {
        enabled && MixerChannel(rawValue: provider) != nil && has_credentials == true && is_active_local != true
    }
}

private struct ActivationResponse: Decodable {
    let ok: Bool?
    let error, activated_label, daemon_note: String?
    let daemon_restarted: Bool?
    let dashboard: TRDashboard?
}

enum AccountSwitch {
    case switching(String)
    case succeeded(String, note: String?)
    case failed(String, message: String)

    var inProgress: Bool {
        if case .switching = self { return true }
        return false
    }

    var accountID: String {
        switch self {
        case .switching(let id), .succeeded(let id, _), .failed(let id, _): id
        }
    }
}

// Atomic bundle updates can unlink the running server, invalidating proc_pidpath.
// Remember just the elected process identity and executable file ID locally.
// A PID alone is unsafe to reuse after an exit or reboot.
private struct DesktopServerIdentity {
    static let key = "nocap.desktopServerIdentity"
    let process: String, file: String

    init?(pid: pid_t, binary: URL) {
        var info = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard pid > 1, proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size,
              info.pbi_uid == getuid(), info.pbi_start_tvsec > 0 else { return nil }
        var fs = stat()
        guard stat(binary.path, &fs) == 0 else { return nil }
        process = "\(pid):\(info.pbi_start_tvsec):\(info.pbi_start_tvusec):\(binary.path)"
        file = "\(fs.st_dev):\(fs.st_ino)"
    }

    var record: [String: String] { ["process": process, "file": file] }

    static func matchesExecutable(pid: pid_t, binary: URL) -> Bool {
        var path = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        guard pid > 1, proc_pidpath(pid, &path, UInt32(path.count)) > 0 else { return false }
        return URL(fileURLWithPath: String(cString: path)).resolvingSymlinksInPath().path == binary.resolvingSymlinksInPath().path
    }

    func hasReplacedBinary(_ saved: [String: Any]?) -> Bool {
        guard let old = saved?["file"] as? String else { return false }
        return saved?["process"] as? String == process && old != file
    }
}

private struct NocapHealth: Decodable {
    let app: String; let ok: Bool; let pid: Int32; let version: String?; let ui_ok: Bool?
    let active_work, desktop_server: Bool?
    var runningWork: Bool { active_work == true }

    // The GUI that started this server may have exited before its first ready
    // probe. Adopt only the actual bundled executable, never an attached CLI.
    func rememberBundledServer(at binary: URL, defaults: UserDefaults = .standard) {
        guard desktop_server == true, let identity = DesktopServerIdentity(pid: pid, binary: binary) else { return }
        let saved = defaults.dictionary(forKey: DesktopServerIdentity.key)
        // Even after an atomic update, keep the original file ID for this
        // process so the next idle probe can complete the pending handoff.
        if saved?["process"] as? String == identity.process, saved?["file"] is String { return }
        guard DesktopServerIdentity.matchesExecutable(pid: pid, binary: binary) else { return }
        defaults.set(identity.record, forKey: DesktopServerIdentity.key)
    }

    // An attached CLI or an old server without the capability must not receive desktop control signals.
    func mayStop(expected: pid_t, updating: Bool?, owned: Bool) -> Bool {
        pid > 1 && pid == expected && desktop_server == true && active_work == false && updating == false && owned
    }
    static func verified(_ data: Data) -> Self? {
        guard let s = try? JSONDecoder().decode(Self.self, from: data), s.app == "nocap", s.ok, s.pid > 0 else { return nil }
        return s
    }
}

enum NocapEndpoint {
    static let base = URL(string: "http://127.0.0.1:4747/")!, port = 4747
    // Local polls are never served from URLCache, so avoid persisting every response to its on-disk store.
    static let session: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        return URLSession(configuration: config)
    }()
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

private let isoDateCache: NSCache<NSString, NSDate> = { let c = NSCache<NSString, NSDate>(); c.countLimit = 512; return c }()

func parseISO8601Date(_ raw: String?) -> Date? {
    guard let raw else { return nil }
    let key = raw as NSString
    if let hit = isoDateCache.object(forKey: key) { return hit as Date }
    guard let date = isoFractionalFmt.date(from: raw) ?? isoStandardFmt.date(from: raw) else { return nil }
    isoDateCache.setObject(date as NSDate, forKey: key)
    return date
}

private var prefersKorean: Bool { UserDefaults.standard.string(forKey: "nocap-lang") == "ko" }

@discardableResult
private func setStudioLanguage(_ value: Any?) -> Bool {
    guard let lang = value as? String, lang == "ko" || lang == "en",
          UserDefaults.standard.string(forKey: "nocap-lang") != lang else { return false }
    UserDefaults.standard.set(lang, forKey: "nocap-lang")
    return true
}

private func t(_ ko: String, _ en: String) -> String { prefersKorean ? ko : en }

/// The popover always hides emails, even while privacy mode is off.
private func maskedEmails(_ text: String) -> String {
    guard text.contains("@") else { return text }
    return emailMaskRegex.stringByReplacingMatches(in: text, range: NSRange(text.startIndex..., in: text), withTemplate: "$1***@$2")
}

private func nativeDisplayText(_ text: String, maskEmails: Bool = UserDefaults.standard.object(forKey: "nocap-privacy") as? Bool ?? true) -> String {
    guard maskEmails else { return text }
    var text = maskedEmails(text)
    // A folder name may contain spaces, so everything up to the end of the line or a quote is hidden.
    if text.contains("/Users/") || text.contains("/home/") {
        text = text.replacingOccurrences(of: #"/(?:Users|home)/[^\n"')]+"#, with: "~/•••", options: .regularExpression)
    }
    return text
}

private func maskedAccountText(_ accounts: [(label: String, provider: String)], _ text: String) -> String {
    // Provider names identify nobody. A plain email already has its own mask.
    let named = accounts.filter { account in
        guard text.contains(account.label) else { return false }
        guard account.label.contains("@") else {
            return MixerChannel(rawValue: account.label.lowercased()) == nil && !account.label.allSatisfy(\.isWhitespace)
        }
        let range = NSRange(account.label.startIndex..., in: account.label)
        return emailMaskRegex.firstMatch(in: account.label, options: .anchored, range: range)?.range != range
    }.sorted { $0.label.count > $1.label.count }
    // Emails first: a label inside an address would split it and leave the rest readable.
    return named.reduce(nativeDisplayText(text, maskEmails: true)) { text, acc in
        let label = "(?<![A-Za-z0-9])\(NSRegularExpression.escapedPattern(for: maskedEmails(acc.label)))(?![A-Za-z0-9])"
        return text.replacingOccurrences(of: label, with: t("\(providerShortCode(acc.provider)) 계정", "\(providerShortCode(acc.provider)) Account"), options: .regularExpression)
    }
}

func providerShortCode(_ p: String) -> String { p == "codex" ? "C" : p == "claude" ? "L" : p == "antigravity" ? "A" : "" }

func formatShortDurationHours(_ hrs: Double, omitZeroHours: Bool = true) -> String {
    if hrs >= 24 { return "\(Int(hrs / 24))d\(Int(hrs.truncatingRemainder(dividingBy: 24)))h" }
    let h = Int(hrs), m = Int((hrs - Double(h)) * 60)
    return (omitZeroHours && h == 0) ? "\(max(1, m))m" : "\(h)h\(m)m"
}

func primaryWindowPercent(_ acc: TRAccount, now: Date, threshold: Int) -> Double? {
    let pair = acc.primaryWindows(at: now, threshold: threshold)
    if let weekly = pair.weekly { return weekly.effectiveRemainingPercent(at: now) }
    guard !acc.isWeeklyOnly else { return nil }
    return (pair.session ?? acc.windows.first { !$0.isScopedSecondaryWindow })?.effectiveRemainingPercent(at: now)
}

// Declaration order is the physical channel order in both the status item and the mixer.
private enum MixerChannel: String, CaseIterable {
    case codex, claude, antigravity

    var number: String {
        switch self { case .codex: "01"; case .claude: "02"; case .antigravity: "03" }
    }
    var code: String {
        switch self { case .codex: "CDX"; case .claude: "CLD"; case .antigravity: "AGY" }
    }
    var activationRoute: String {
        switch self {
        case .codex: "activate-codex"
        case .claude: "activate-claude"
        case .antigravity: "activate-antigravity"
        }
    }

    func accounts(in dash: TRDashboard) -> [TRAccount] {
        dash.accounts.filter { $0.provider == rawValue }
    }

    func remaining(in dash: TRDashboard, now: Date = Date()) -> Double? {
        meanPercent(accounts(in: dash).filter(\.enabled).compactMap { primaryWindowPercent($0, now: now, threshold: dash.poolThreshold) })
    }
}

private func meanPercent(_ values: [Double]) -> Double? {
    values.isEmpty ? nil : (values.reduce(0, +) / Double(values.count)).clamped(to: 0...100)
}

private func litSegments(_ percent: Double?, count: Int) -> Int {
    guard let percent, percent > 0 else { return 0 }
    return max(1, Int((percent.clamped(to: 0...100) * Double(count) / 100).rounded()))
}

private struct Recovery {
    let hours: Double
    let weekly: Bool
    var label: String { "\(weekly ? "7D" : "5H") \(formatShortDurationHours(hours))" }

    static func upcoming(_ accounts: [TRAccount], now: Date, threshold: Int = 1) -> [Recovery] {
        var events: [Recovery] = []
        for account in accounts where account.enabled {
            let pair = account.primaryWindows(at: now, threshold: threshold)
            for (window, weekly) in [(pair.session, false), (pair.weekly, true)] {
                guard let date = parseISO8601Date(window?.resets_at) else { continue }
                let hours = date.timeIntervalSince(now) / 3600
                if hours > 0 && hours <= 6 { events.append(Recovery(hours: hours, weekly: weekly)) }
            }
        }
        return events.sorted { $0.hours < $1.hours }
    }
}

func computeOverallRemainingPercent(_ dash: TRDashboard, now: Date = Date()) -> Int? {
    var totalRem = 0.0, totalCap = 0.0
    for acc in dash.accounts where acc.enabled {
        if let rem = acc.token_estimate.remaining_weekly_tokens, acc.token_estimate.weekly_capacity_tokens > 0 {
            let cap = Double(acc.token_estimate.weekly_capacity_tokens)
            let weekly = acc.primaryWindows(at: now, threshold: dash.poolThreshold).weekly
            let effectiveRem = (weekly?.isResetElapsed(at: now) == true) ? cap : Double(rem)
            totalRem += effectiveRem; totalCap += cap
        }
    }
    if totalCap > 0 { return Int(((totalRem / totalCap) * 100.0).rounded().clamped(to: 0...100)) }
    let pcts = dash.accounts.filter(\.enabled).compactMap { primaryWindowPercent($0, now: now, threshold: dash.poolThreshold) }
    return pcts.isEmpty ? nil : Int((pcts.reduce(0, +) / Double(pcts.count)).rounded().clamped(to: 0...100))
}

func formatMenuBarTitle(_ dash: TRDashboard, now: Date = Date()) -> String {
    let prefix = (dash.service_status ?? []).contains { $0.indicator != "none" && $0.indicator != "unknown" } ? "⚠ " : ""
    switch dash.menu_bar_mode ?? "overall" {
    case "icon": return ""
    case "providers":
        let parts: [String] = MixerChannel.allCases.compactMap { channel in
            channel.remaining(in: dash, now: now).map { "\(providerShortCode(channel.rawValue))\(quotaNumber($0))" }
        }
        if !parts.isEmpty { return prefix + parts.joined(separator: " ") }
    case "top", "cook_first":
        if let top = dash.recommendations.first(where: \.isEligible) {
            let acct = dash.accounts.first(where: { $0.id == top.account_id })
            let pair = acct?.primaryWindows(at: now, threshold: dash.poolThreshold)
            let resetElapsed = (pair?.weekly ?? pair?.session)?.isResetElapsed(at: now) == true
            let recommended = resetElapsed || acct?.provider == "antigravity" ? nil : top.weekly_remaining
            if let pct = recommended ?? acct.flatMap({ primaryWindowPercent($0, now: now, threshold: dash.poolThreshold) }) {
                return "\(prefix)#1 \(quotaNumber(pct))%"
            }
        }
    case "urgent_reset":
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
                else if win.isScopedSecondaryWindow && win.hasWeeklyCadence { take(.scopedWeekly, h, t("\(tag) 개별 한도 · \(win.label)", "\(tag) scoped · \(win.label)")) }
            }
            if let bankedH = acc.earliest_banked_expiry_hours, bankedH > 0 { take(.usableWeekly, bankedH, tag) }
        }
        if let b = best { return "\(prefix)\(b.2.isEmpty ? "" : "\(b.2) ")\(formatShortDurationHours(b.1, omitZeroHours: false))" }
    default: break
    }
    return computeOverallRemainingPercent(dash, now: now).map { "\(prefix)\($0)%" } ?? "\(prefix)--%"
}

func quotaBarColor(_ pct: Double?) -> Color {
    guard let p = pct else { return .secondary }
    return p <= 15 ? NocapPalette.red : p <= 35 ? NocapPalette.amber : NocapPalette.green
}

func providerColor(_ p: String) -> Color {
    p == "antigravity" ? NocapPalette.blue : p == "codex" ? NocapPalette.emerald : p == "claude" ? NocapPalette.amber : .gray
}

func remoteStatusSummary(_ status: TRRemoteStatus?, now: Date = Date()) -> String {
    guard let s = status else { return t("확인 중…", "Checking…") }
    if s.desired_enabled == true && !s.listening { return t("다시 연결 중…", "Reconnecting…") }
    guard s.enabled else { return t("꺼짐", "Off") }
    let mode: String = switch s.tunnel_mode ?? "none" {
    case "cloudflare": "Cloudflare"
    case "tailscale_serve": "Tailscale"
    default: (s.tailscale_ip.map { !$0.isEmpty && s.bind_address == $0 } ?? false) ? "Tailscale" : t("직접 연결", "Direct")
    }
    guard s.listening else { return t("\(mode) · 시작 중…", "\(mode) · starting…") }
    let devs = s.devices ?? []
    var parts = [mode, t("기기 \(devs.count)대", devs.count == 1 ? "1 device" : "\(devs.count) devices")]
    let active = devs.filter { $0.connected ?? parseISO8601Date($0.last_seen_at).map { now.timeIntervalSince($0) < 120 } ?? false }.count
    if active > 0 { parts.append(t("\(active)대 연결됨", "\(active) active")) }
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
        lock.unlock()
        if same {
            if let newEtag { lock.lock(); etags[key] = newEtag; lock.unlock() }
            return .unchanged
        }
        do {
            let decoded = try JSONDecoder().decode(T.self, from: data)
            lock.lock()
            hashes[key] = digest
            if let newEtag { etags[key] = newEtag }
            lock.unlock()
            return .updated(decoded)
        } catch { return .failed(error) }
    }

    func invalidate(_ key: String) { lock.lock(); etags.removeValue(forKey: key); hashes.removeValue(forKey: key); lock.unlock() }
}

private func providerDisplayName(_ raw: String?) -> String? {
    guard let raw, !raw.isEmpty else { return nil }
    switch raw.lowercased() {
    case "codex": return "OpenAI Codex"
    case "claude": return "Claude"
    case "antigravity": return "Antigravity"
    default: return raw
    }
}

func autoRedeemPopoverCopy(_ dash: TRDashboard, now: Date = Date(),
                           maskEmails: Bool = UserDefaults.standard.object(forKey: "nocap-privacy") as? Bool ?? true)
    -> (title: String, detail: String, keepAwake: Bool, recentOutcome: String?)? {
    let ar = dash.auto_redeem_status
    let armed = ar?.armed_count ?? 0, keepAwake = (ar?.keep_awake_active ?? false) || (dash.keep_awake_for_banked_redeem ?? false)
    var labels = dash.accounts.map { (label: $0.label, provider: $0.provider) }
    if let next = ar?.next_account_label { labels.append((next, ar?.next_provider ?? "")) }
    if let last = ar?.last_attempt_account_label { labels.append((last, ar?.last_attempt_provider ?? "")) }
    func display(_ parts: [String?]) -> String {
        let text = parts.compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: " · ")
        return maskEmails ? maskedAccountText(labels, text) : text
    }
    let age = parseISO8601Date(ar?.last_attempt_at).map { now.timeIntervalSince($0) }
    let recentOutcome: String? = if let age, (0...21600).contains(age) { ar?.last_attempt_outcome } else { nil }
    guard armed > 0 || keepAwake else {
        guard let ar, let age, let recentOutcome else { return nil }
        let result: String
        switch recentOutcome {
        case "redeemed": result = t("완료", "completed")
        case "failed": result = t("실패", "failed")
        case "missed": result = t("놓침", "missed")
        case "skipped": result = t("건너뜀", "skipped")
        default: return nil
        }
        let title = display([t("리셋권 자동 사용 \(result)", "Auto-redeem \(result)"), providerDisplayName(ar.last_attempt_provider), ar.last_attempt_account_label])
        let duration = formatShortDurationHours(age / 3600)
        let elapsed = age < 60 ? t("방금", "just now") : t("\(duration) 전", "\(duration) ago")
        let note = ar.last_attempt_detail ?? (recentOutcome == "redeemed" ? nil : ar.last_attempt_error)
        return (title, display([ar.last_attempt_credit_label, note, elapsed]), false, recentOutcome)
    }
    var parts = [armed > 0 ? t("리셋권 자동 사용 대기 ×\(armed)", "Auto-redeem armed ×\(armed)") : t("리셋권 자동 사용 중", "Auto-redeem active")]
    if let dt = parseISO8601Date(ar?.next_trigger_at) {
        let hrs = dt.timeIntervalSince(now) / 3600.0
        let duration = formatShortDurationHours(hrs)
        parts.append(hrs > 0 ? t("\(duration) 후", "in \(duration)") : t("지금", "due now"))
    }
    if let acct = ar?.next_account_label, !acct.isEmpty { parts.append(acct) }
    var detail = keepAwake
        ? t("Mac 잠자기를 방지하고 있습니다. 덮개를 닫거나 잠자기 모드로 전환하면 자동 사용이 취소됩니다.", "Keeping Mac awake — lid-close or sleep cancels auto-redeem.")
        : t("만료 전까지 Mac을 켜 두세요. 덮개를 닫거나 잠자기 모드로 전환하면 자동 사용이 취소됩니다.", "Keep Mac awake before expiry — lid-close or sleep cancels auto-redeem.")
    let error = (recentOutcome == "redeemed" || recentOutcome == "deferred") ? nil : ar?.last_attempt_error
    if let note = [ar?.next_skip_reason, error].compactMap({ $0 }).first(where: { !$0.isEmpty }) {
        detail += " (\(note))"
    }
    if recentOutcome == "redeemed" {
        detail += t("\n최근 자동 사용 성공", "\nLast auto-redeem succeeded")
        if let note = ar?.last_attempt_detail ?? ar?.last_attempt_credit_label, !note.isEmpty { detail += " · \(note)" }
    }
    return (display(parts), display([detail]), keepAwake, recentOutcome)
}

private func autoRedeemBannerStyle(armed: Int, keepAwake: Bool, recentOutcome: String?) -> (color: Color, icon: String) {
    if armed == 0 && recentOutcome == "redeemed" { return (NocapPalette.green, "checkmark.circle.fill") }
    if armed == 0 && (recentOutcome == "failed" || recentOutcome == "missed") { return (NocapPalette.red, "exclamationmark.triangle.fill") }
    return (NocapPalette.amber, keepAwake ? "bolt.circle.fill" : "bolt.circle")
}

func resolvedNotificationDrainInterval(isSystemAsleep: Bool, isScreenAsleep: Bool, isSessionLocked: Bool,
                                       isUIVisible: Bool) -> TimeInterval {
    if isSystemAsleep || isSessionLocked { return 0 }
    if isScreenAsleep { return 15.0 }
    return isUIVisible ? 3.0 : 5.0
}

func resolvedUIVisibility(isPopoverShown: Bool, isWindowVisible: Bool, isMiniaturized: Bool, isOccluded: Bool,
                          keepAwakeForBankedRedeem: Bool) -> Bool {
    // A covered window keeps the active cadence while a banked redeem is close: polling is also how a dead daemon gets restarted.
    isPopoverShown || (isWindowVisible && !isMiniaturized && (!isOccluded || keepAwakeForBankedRedeem))
}

func resolvedPollCadence(isSystemAsleep: Bool, isScreenAsleep: Bool, isSessionLocked: Bool,
                         isUIVisible: Bool, isKeepAwakeNeeded: Bool, keepAwakeForBankedRedeem: Bool,
                         hasArmedBankedRedeem: Bool = false,
                         hasScheduledBots: Bool = false) -> RadarStore.PollCadence {
    if isSystemAsleep { return .paused }
    if isScreenAsleep || isSessionLocked {
        if keepAwakeForBankedRedeem { return .background }
        // Active runs are part of isKeepAwakeNeeded. Scheduled bots need polling too, or a run that starts now is never noticed.
        return (isKeepAwakeNeeded || hasArmedBankedRedeem || hasScheduledBots) ? .idleKeepAwake : .paused
    }
    return isUIVisible ? .active : .background
}

fileprivate func isDaemonDownConnectionError(_ error: Error?, depth: Int = 0) -> Bool {
    guard let error, depth < 4 else { return false }
    if let urlError = error as? URLError {
        switch urlError.code {
        case .cannotConnectToHost, .networkConnectionLost, .cannotFindHost, .notConnectedToInternet:
            return true
        default:
            break
        }
    }
    let nsError = error as NSError
    if nsError.domain == NSURLErrorDomain {
        switch nsError.code {
        case NSURLErrorCannotConnectToHost, NSURLErrorNetworkConnectionLost, NSURLErrorCannotFindHost, NSURLErrorNotConnectedToInternet:
            return true
        default:
            break
        }
    }
    if nsError.domain == NSPOSIXErrorDomain {
        switch Int32(nsError.code) {
        case ECONNREFUSED, ECONNRESET, EPIPE:
            return true
        default:
            break
        }
    }
    if let underlying = nsError.userInfo[NSUnderlyingErrorKey] as? Error {
        return isDaemonDownConnectionError(underlying, depth: depth + 1)
    }
    return false
}

// MARK: - RadarStore

final class RadarStore: ObservableObject {
    enum PollCadence: Equatable {
        case active, background, idleKeepAwake, paused
        var interval: TimeInterval? { self == .active ? 30 : self == .background ? 60 : self == .idleKeepAwake ? 120 : nil }
    }

    @Published var dashboard: TRDashboard?
    @Published var notificationAuthDenied = false
    // The native gauge can stand alone even on servers that only accept text modes.
    private static let iconOnlyKey = "nocap.menuBarIconOnly"
    @Published private var iconOnly = UserDefaults.standard.bool(forKey: RadarStore.iconOnlyKey)
    var menuBarMode: String { iconOnly ? "icon" : dashboard?.menu_bar_mode ?? "overall" }
    @Published var loading = false
    @Published var errorText: String?
    @Published private(set) var launchAtLogin = false
    @Published private(set) var setupBusy = false
    @Published var updateAvailable = false
    @Published var updateVersionLabel: String?
    @Published private(set) var isUpdating = false {
        didSet { if oldValue != isUpdating { onUpdatingChange?(isUpdating) } }
    }
    @Published private(set) var updateError: String?
    @Published private(set) var updateReady = false
    @Published private(set) var remote: TRRemoteStatus?
    @Published var remoteBusy = false
    @Published var remoteError: String?
    @Published private(set) var pendingApprovalThreads: [PendingApprovalThread] = []
    @Published private(set) var interruptedThreads: [InterruptedThread] = []
    @Published private(set) var runningAgentCount = 0
    @Published private(set) var activeBotRunCount = 0
    @Published private(set) var hasScheduledBots = false
    @Published private(set) var needsYouItems: [TRNeedsYouItem] = []
    @Published private(set) var needsYouCount = 0
    @Published private(set) var activityUnavailable = false
    @Published private(set) var accountSwitch: AccountSwitch?
    var pendingApprovalCount: Int { pendingApprovalThreads.reduce(0) { $0 + $1.count } }
    var interruptedCount: Int { interruptedThreads.count }
    var hasActiveBotRun: Bool { activeBotRunCount > 0 }

    var onStatusChange: (() -> Void)?
    var onConnectionLost, onRemoteNeedsPairing: (() -> Void)?
    var onKeepAwakeChange: ((Bool) -> Void)?
    var onUpdatingChange: ((Bool) -> Void)?

    private let cache = ConditionalFetchCache(), failureLimit = 4
    private var timer: Timer?, cadence: PollCadence = .paused, lastPollDate = Date.distantPast
    private var latestRequestID: UInt64 = 0, remoteSeq = PollSequence()
    private var updateSeq = PollSequence(), updateFailures = 0
    private var fetchingActivity = false, fetchingBots = false, fetchingNeedsYou = false, fetchingRemote = false, pendingRemote = false
    private var pendingActivity = false, pendingBots = false
    private var inFlightRegular = false, inFlightForce = false, pendingRegular = false
    private var hasActiveTurn = false, keepAwakeForBankedRedeem = false, hasArmedBankedRedeem = false
    private var lastKnownDesiredRemote = false, lastKnownDesiredRemoteAt: Date?
    private let desiredRemoteFailureTTL: TimeInterval = 600
    private var lastKeepAwake: Bool?, lastBankedKeepAwake: Bool?, lastArmedBankedRedeem: Bool?, lastHasScheduledBots: Bool?
    private var remoteFailures = 0, activityFailures = 0, botsFailures = 0, needsYouFailures = 0, dashboardFailures = 0

    var isKeepAwakeForBankedRedeem: Bool { keepAwakeForBankedRedeem }
    var isArmedBankedRedeem: Bool { hasArmedBankedRedeem }
    var isKeepAwakeNeeded: Bool {
        let rememberedRemote = lastKnownDesiredRemote &&
            (lastKnownDesiredRemoteAt.map { Date().timeIntervalSince($0) < desiredRemoteFailureTTL } ?? false)
        // Active bot runs hold keep-awake; pending Needs You items and interrupted threads never hold keep-awake.
        return (remote?.desired_enabled ?? remote?.enabled ?? rememberedRemote) || hasActiveTurn || hasActiveBotRun || keepAwakeForBankedRedeem
    }
    private(set) var hasStartedPolling = false
    func startPolling(cadence: PollCadence = .active) { hasStartedPolling = true; setPollingCadence(cadence, immediateIfStale: true); fetchSetupStatus(); fetchUpdateStatus() }
    func stopPolling() { timer?.invalidate(); timer = nil; cadence = .paused }
    private func pollTick() { lastPollDate = Date(); refresh(forceBackend: false); refreshKeepAwakeSignals() }
    func refreshKeepAwakeSignals() { fetchRemoteStatus(); fetchThreadActivity(); fetchBotActivity() }
    fileprivate func hasElapsedQuotaWindow(at now: Date = Date()) -> Bool {
        dashboard?.accounts.contains { acc in
            acc.enabled && acc.windows.contains { $0.isResetElapsed(at: now) }
        } ?? false
    }
    private func publishKeepAwake() {
        let n = isKeepAwakeNeeded
        if lastKeepAwake != n || lastBankedKeepAwake != keepAwakeForBankedRedeem
            || lastArmedBankedRedeem != hasArmedBankedRedeem || lastHasScheduledBots != hasScheduledBots {
            lastKeepAwake = n; lastBankedKeepAwake = keepAwakeForBankedRedeem
            lastArmedBankedRedeem = hasArmedBankedRedeem; lastHasScheduledBots = hasScheduledBots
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
        NocapEndpoint.session.dataTask(with: req) { [weak self] data, resp, err in
            guard let self else { return }
            let out = self.cache.process(T.self, key: key, data: data, response: resp, error: err)
            DispatchQueue.main.async { onOutcome(out) }
        }.resume()
    }

    private func sendJSON(_ path: String, method: String = "POST", body: [String: Any]? = nil, timeout: TimeInterval = 10,
                          done: ((Data?, HTTPURLResponse?, Error?) -> Void)? = nil) {
        guard let req = NocapEndpoint.jsonRequest(path, method: method, body: body, timeout: timeout) else { return }
        NocapEndpoint.session.dataTask(with: req) { data, resp, err in
            DispatchQueue.main.async { done?(data, resp as? HTTPURLResponse, err) }
        }.resume()
    }

    func fetchRemoteStatus() {
        guard !remoteBusy else { return } // The toggle always refreshes on completion.
        // Serialize the immediate and post-probe reads so they share a consistent cache.
        guard !fetchingRemote else { pendingRemote = true; return }
        let reqID = remoteSeq.next()
        fetchingRemote = true
        cachedGet("remote/status", key: "remote") { [weak self] (out: ConditionalFetchCache.Outcome<TRRemoteStatus>) in
            guard let self else { return }
            self.fetchingRemote = false
            if reqID == self.remoteSeq.current {
                self.applyRemoteStatus(out)
            } else {
                self.cache.invalidate("remote") // The toggle superseded this GET.
            }
            if self.pendingRemote {
                self.pendingRemote = false
                self.fetchRemoteStatus()
            }
        }
    }

    fileprivate func applyRemoteStatus(_ outcome: ConditionalFetchCache.Outcome<TRRemoteStatus>) {
        switch outcome {
        case .unchanged:
            remoteFailures = 0
            if lastKnownDesiredRemote { lastKnownDesiredRemoteAt = Date() }
        case .updated(let status):
            remoteFailures = 0
            lastKnownDesiredRemote = status.desired_enabled ?? status.enabled
            lastKnownDesiredRemoteAt = lastKnownDesiredRemote ? Date() : nil
            remote = status
            if status.enabled && status.listening && remoteError != nil { remoteError = nil }
            publishKeepAwake()
        case .failed:
            remoteFailures += 1
            if remoteFailures >= failureLimit {
                // Discard stale listener details, but retain the user's keep-awake intent.
                cache.invalidate("remote")
                if remote != nil { remote = nil }
                publishKeepAwake()
            }
        }
    }

    func refreshActivityBeforeSleep() {
        // An in-flight poll may predate the turn that just started. Take one fresh sample before polling pauses.
        pendingActivity = fetchingActivity; pendingBots = fetchingBots
        fetchThreadActivity(); fetchBotActivity()
    }

    func fetchThreadActivity() {
        // Share one conditional request when opening the popover coincides with a poll.
        guard !fetchingActivity else { return }
        fetchingActivity = true
        cachedGet("harness/threads", key: "threads") { [weak self] (out: ConditionalFetchCache.Outcome<[TRThreadActivity]>) in
            guard let self else { return }
            self.fetchingActivity = false
            self.applyThreadOutcome(out)
            if self.pendingActivity { self.pendingActivity = false; self.fetchThreadActivity() }
        }
    }

    fileprivate func applyThreadOutcome(_ outcome: ConditionalFetchCache.Outcome<[TRThreadActivity]>) {
        switch outcome {
        case .unchanged: activityFailures = 0
        case .updated(let threads):
            activityFailures = 0
            if activityUnavailable { activityUnavailable = false }
            applyThreadActivity(threads)
        case .failed(let error):
            activityFailures += 1
            let lostConnection = isDaemonDownConnectionError(error)
            if lostConnection && hasActiveTurn && activityFailures == 1 {
                // A single dropped connection can leave the turn running. Recheck now, before
                // releasing the last sleep assertion would also stop polling on a locked Mac.
                pendingActivity = true
            } else if lostConnection || activityFailures >= failureLimit {
                cache.invalidate("threads")
                if !activityUnavailable { activityUnavailable = true }
                applyThreadActivity([])
            }
        }
    }

    fileprivate func applyThreadActivity(_ threads: [TRThreadActivity]) {
        let waiting = threads.compactMap(PendingApprovalThread.init)
        let interrupted = threads.compactMap(InterruptedThread.init)
        let running = threads.lazy.filter { $0.isActive && !$0.isInterrupted && $0.approvalCount == 0 }.count
        // Interrupted sessions are stopped and must never hold keep-awake / idleSystemSleepDisabled.
        hasActiveTurn = threads.contains { $0.isActive && !$0.isInterrupted } || !waiting.isEmpty
        if runningAgentCount != running { runningAgentCount = running }
        var statusChanged = false
        if pendingApprovalThreads != waiting {
            pendingApprovalThreads = waiting
            statusChanged = true
        }
        if interruptedThreads != interrupted {
            interruptedThreads = interrupted
            statusChanged = true
        }
        if statusChanged { onStatusChange?() }
        publishKeepAwake()
    }

    func fetchBotActivity() {
        if !fetchingBots {
            fetchingBots = true
            cachedGet("bots", key: "bots") { [weak self] (out: ConditionalFetchCache.Outcome<TRBotsListResponse>) in
                guard let self else { return }
                self.fetchingBots = false
                self.applyBotsOutcome(out)
                if self.pendingBots { self.pendingBots = false; self.fetchBotActivity() }
            }
        }
        if !fetchingNeedsYou {
            fetchingNeedsYou = true
            cachedGet("bots/needs-you?status=pending", key: "needs_you") { [weak self] (out: ConditionalFetchCache.Outcome<TRNeedsYouListResponse>) in
                guard let self else { return }
                self.fetchingNeedsYou = false
                self.applyNeedsYouOutcome(out)
            }
        }
    }

    // hasScheduledBots stays set: the schedule outlives a daemon restart, and locked-screen polling has to resume after one.
    fileprivate func clearActiveBotRunsForDaemonDown(notifyStatus: Bool = true) {
        cache.invalidate("bots")
        let changed = activeBotRunCount != 0
        if changed { activeBotRunCount = 0 }
        if changed && notifyStatus { onStatusChange?() }
        publishKeepAwake()
    }

    fileprivate func applyBotsOutcome(_ outcome: ConditionalFetchCache.Outcome<TRBotsListResponse>) {
        switch outcome {
        case .unchanged:
            botsFailures = 0
        case .updated(let response):
            botsFailures = 0
            applyBotsList(response)
        case .failed(let error):
            botsFailures += 1
            if isDaemonDownConnectionError(error) || botsFailures >= failureLimit {
                clearActiveBotRunsForDaemonDown(notifyStatus: true)
            }
        }
    }

    fileprivate func applyBotsList(_ response: TRBotsListResponse) {
        var statusChanged = false
        let nextActive = max(0, response.active_run_count ?? 0)
        if activeBotRunCount != nextActive {
            activeBotRunCount = nextActive
            statusChanged = true
        }
        if let bots = response.bots {
            let scheduled = bots.contains(where: \.isScheduled)
            if hasScheduledBots != scheduled { hasScheduledBots = scheduled }
        }
        if let inline = response.pending_items {
            let pending = inline.filter { $0.isPending && !$0.id.isEmpty }
            if needsYouItems != pending {
                needsYouItems = pending
                statusChanged = true
            }
            let nextNeedsYou = max(pending.count, max(0, response.pending_needs_you_count ?? pending.count))
            if needsYouCount != nextNeedsYou {
                needsYouCount = nextNeedsYou
                statusChanged = true
            }
        } else if let reported = response.pending_needs_you_count {
            let nextNeedsYou = max(0, reported)
            if nextNeedsYou == 0, !needsYouItems.isEmpty {
                needsYouItems = []
                cache.invalidate("needs_you")
                statusChanged = true
            } else if nextNeedsYou != needsYouCount, needsYouItems.count != nextNeedsYou {
                cache.invalidate("needs_you")
            }
            if needsYouCount != nextNeedsYou {
                needsYouCount = nextNeedsYou
                statusChanged = true
            }
        }
        if statusChanged { onStatusChange?() }
        publishKeepAwake()
    }

    fileprivate func applyNeedsYouOutcome(_ outcome: ConditionalFetchCache.Outcome<TRNeedsYouListResponse>) {
        switch outcome {
        case .unchanged:
            needsYouFailures = 0
        case .updated(let response):
            needsYouFailures = 0
            applyNeedsYouList(response)
        case .failed:
            needsYouFailures += 1
            if needsYouFailures >= failureLimit {
                cache.invalidate("needs_you")
                if !needsYouItems.isEmpty || needsYouCount != 0 {
                    needsYouItems = []
                    needsYouCount = 0
                    onStatusChange?()
                }
            }
        }
    }

    fileprivate func applyNeedsYouList(_ response: TRNeedsYouListResponse) {
        var statusChanged = false
        let pending = (response.items ?? []).filter { $0.isPending && !$0.id.isEmpty }
        if needsYouItems != pending {
            needsYouItems = pending
            statusChanged = true
        }
        let nextCount = max(pending.count, max(0, response.pending_count ?? pending.count))
        if needsYouCount != nextCount {
            needsYouCount = nextCount
            statusChanged = true
        }
        if statusChanged { onStatusChange?() }
        publishKeepAwake()
    }

    func setRemoteEnabled(_ enabled: Bool) {
        guard !remoteBusy else { return }
        _ = remoteSeq.next()
        remoteBusy = true; remoteError = nil
        let finish: (Data?, HTTPURLResponse?, Error?) -> Void = { [weak self] data, http, err in
            guard let self else { return }
            let ok = http.map { (200...299).contains($0.statusCode) } ?? false
            self.remoteBusy = false
            self.remoteError = ok ? nil : (
                data.flatMap { (try? JSONSerialization.jsonObject(with: $0) as? [String: Any])?["error"] as? String }.flatMap { $0.isEmpty ? nil : $0 }
                ?? err?.localizedDescription ?? t("원격 접속 설정을 변경하지 못했습니다.", "Remote access could not be changed")
            )
            self.cache.invalidate("remote")
            if ok, let decoded = data.flatMap({ try? JSONDecoder().decode(TRRemoteStatus.self, from: $0) }) {
                self.applyRemoteStatus(.updated(decoded))
            }
            self.fetchRemoteStatus()
        }
        guard enabled else {
            lastKnownDesiredRemote = false
            lastKnownDesiredRemoteAt = nil
            sendJSON("remote/disable", body: nil, timeout: 60, done: finish)
            return
        }
        // Refresh Tailscale CertDomains before picking the route so turning on HTTPS takes effect immediately.
        let req = URLRequest(url: NocapEndpoint.api("remote/status?refresh=1"), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)
        NocapEndpoint.session.dataTask(with: req) { [weak self] data, resp, _ in
            let fresh = (resp as? HTTPURLResponse).map { (200...299).contains($0.statusCode) } == true
                ? data.flatMap { try? JSONDecoder().decode(TRRemoteStatus.self, from: $0) }
                : nil
            DispatchQueue.main.async {
                guard let self else { return }
                let source = fresh ?? self.remote
                guard let route = source?.preferredRoute else {
                    self.remoteBusy = false
                    self.onRemoteNeedsPairing?()
                    return
                }
                var body: [String: Any] = ["bind_addr": route.bindAddress, "tunnel": route.tunnel]
                if let port = source?.port, port > 0 { body["port"] = port }
                self.sendJSON("remote/enable", body: body, timeout: 60, done: finish)
            }
        }.resume()
    }

    func fetchUpdateStatus() {
        if !isUpdating { requestUpdate(apply: false) }
    }

    func applyUpdate() {
        guard !isUpdating else { return }
        updateError = nil; updateReady = false; updateFailures = 0; isUpdating = true
        requestUpdate(apply: true)
    }

    private func requestUpdate(apply: Bool) {
        let id = updateSeq.next()
        let path = apply ? "update/apply?lang=\(prefersKorean ? "ko" : "en")" : "update/status"
        sendJSON(path, method: apply ? "POST" : "GET", timeout: apply ? 30 : 8) { [weak self] data, http, error in
            guard let self, self.updateSeq.current == id else { return }
            self.receiveUpdate(apply: apply, data: data, status: http?.statusCode, error: error)
            if self.isUpdating {
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [weak self] in
                    guard let self, self.updateSeq.current == id else { return }
                    self.requestUpdate(apply: false)
                }
            }
        }
    }

    fileprivate func receiveUpdate(apply: Bool, data: Data?, status: Int?, error: Error?) {
        let ok = error == nil && (200...299).contains(status ?? 0)
        if ok, let data, let result = try? JSONDecoder().decode(TRUpdateStatus.self, from: data) {
            updateFailures = 0
            updateAvailable = result.availableForInstall
            updateVersionLabel = updateAvailable ? result.versionLabel : nil
            // Idle background checks also write last_error. Only surface a failure after seeing an update run.
            if result.updating || result.last_error == nil { updateError = nil }
            else if isUpdating { updateError = result.last_error }
            updateReady = !result.updating && !result.update_available && result.last_error == nil && result.progress != nil
            isUpdating = result.updating
        } else if apply && ok {
            isUpdating = true
        } else if apply || isUpdating {
            updateFailures += 1
            guard apply || updateFailures >= failureLimit else { return }
            let reason = data.flatMap { (try? JSONSerialization.jsonObject(with: $0) as? [String: Any])?["error"] as? String }
            updateError = reason.flatMap { $0.isEmpty ? nil : $0 } ?? error?.localizedDescription
                ?? (apply ? t("업데이트를 시작하지 못했습니다.", "Could not start the update.")
                          : t("업데이트 상태를 확인하지 못했습니다.", "Could not check update status."))
            isUpdating = false
        }
    }

    // A slow read from opening the popover must not overwrite a later login change.
    fileprivate func beginSetupRequest() -> Bool {
        guard !setupBusy else { return false }
        setupBusy = true
        return true
    }

    fileprivate func finishSetupRequest(_ enabled: Bool?) {
        if let enabled { launchAtLogin = enabled }
        setupBusy = false
    }

    func fetchSetupStatus() {
        guard beginSetupRequest() else { return }
        cachedGet("setup/status", key: "setup") { [weak self] (out: ConditionalFetchCache.Outcome<TRSetupStatus>) in
            if case .updated(let d) = out { self?.finishSetupRequest(d.launch_at_login) }
            else { self?.finishSetupRequest(nil) }
        }
    }

    func setLaunchAtLogin(_ next: Bool) {
        guard beginSetupRequest() else { return }
        sendJSON("setup/autostart", body: ["enabled": next]) { [weak self] data, http, error in
            self?.finishLoginChange(data: data, http: http, error: error)
        }
    }

    fileprivate func finishLoginChange(data: Data?, http: HTTPURLResponse?, error: Error?) {
        cache.invalidate("setup")
        guard error == nil, let http, http.statusCode == 200,
              NocapEndpoint.matches(http.url, requested: NocapEndpoint.api("setup/autostart")),
              let data, let status = try? JSONDecoder().decode(TRSetupStatus.self, from: data) else {
            finishSetupRequest(nil)
            return
        }
        finishSetupRequest(status.launch_at_login)
    }

    func activateAccount(provider: String, accountId: String) {
        guard accountSwitch?.inProgress != true else { return }
        guard let channel = MixerChannel(rawValue: provider), !accountId.isEmpty,
              let encoded = NocapEndpoint.pathSegment(accountId),
              dashboard?.accounts.contains(where: { $0.id == accountId && $0.provider == provider && $0.canSwitch }) == true else {
            accountSwitch = .failed(accountId, message: t("더 이상 이 계정으로 전환할 수 없습니다.", "This account is no longer available for switching."))
            return
        }
        accountSwitch = .switching(accountId)
        let path = "accounts/\(encoded)/\(channel.activationRoute)?lang=\(prefersKorean ? "ko" : "en")"
        sendJSON(path, timeout: 60) { [weak self] data, http, error in
            self?.finishActivation(accountId: accountId, requested: NocapEndpoint.api(path), data: data, http: http, error: error)
        }
    }

    fileprivate func finishActivation(accountId: String, requested: URL, data: Data?, http: HTTPURLResponse?, error: Error?) {
        guard error == nil, let http, NocapEndpoint.matches(http.url, requested: requested) else {
            accountSwitch = .failed(accountId, message: error?.localizedDescription ?? t("계정 전환 응답을 확인하지 못했습니다.", "Could not verify the switch response."))
            return
        }
        let response = data.flatMap { try? JSONDecoder().decode(ActivationResponse.self, from: $0) }
        guard (200...299).contains(http.statusCode), let response, response.ok == true else {
            let message = response?.error?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let fallback = t("예상치 못한 계정 전환 응답입니다(HTTP \(http.statusCode)).", "Unexpected switch response (HTTP \(http.statusCode)).")
            accountSwitch = .failed(accountId, message: message.isEmpty ? fallback : message)
            return
        }

        if let snapshot = response.dashboard {
            // An older poll must not overwrite the active account returned by the POST.
            latestRequestID &+= 1
            cache.invalidate("dashboard")
            loading = false
            applyDashboard(snapshot)
        } else {
            refresh(forceBackend: false)
        }
        accountSwitch = .succeeded(accountId, note: response.daemon_note)
        let delay: TimeInterval = response.daemon_note == nil ? 2.5 : 6
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
            if case .succeeded(let id, _) = self?.accountSwitch, id == accountId { self?.accountSwitch = nil }
        }
    }

    fileprivate func applyDashboard(_ decoded: TRDashboard) {
        if decoded.account_store_unavailable == true {
            // An unchanged poll would otherwise clear the error without a usable dashboard.
            cache.invalidate("dashboard")
            dashboard = nil
            errorText = t("저장된 계정 정보를 읽을 수 없습니다.", "Could not read the saved accounts.")
        } else {
            dashboard = decoded
            if errorText != nil { errorText = nil }
        }
        dashboardFailures = 0
        if case .failed = accountSwitch { accountSwitch = nil }
        if let active = decoded.bots_active_runs {
            let clamped = max(0, active)
            if activeBotRunCount != clamped {
                activeBotRunCount = clamped
                cache.invalidate("bots")
            }
        }
        if let pending = decoded.bots_pending_needs_you {
            let clamped = max(0, pending)
            if clamped == 0, !needsYouItems.isEmpty { needsYouItems = [] }
            if needsYouCount != clamped {
                needsYouCount = clamped
                cache.invalidate("needs_you")
            }
        }
        keepAwakeForBankedRedeem = (decoded.keep_awake_for_banked_redeem ?? false) || (decoded.auto_redeem_status?.keep_awake_active ?? false)
        hasArmedBankedRedeem = (decoded.auto_redeem_status?.armed_count ?? 0) > 0
        publishKeepAwake()
        onStatusChange?()
    }

    private func setIconOnly(_ enabled: Bool) {
        guard iconOnly != enabled else { return }
        iconOnly = enabled
        UserDefaults.standard.set(enabled, forKey: Self.iconOnlyKey)
        onStatusChange?()
    }

    func studioSavedMenuBarMode() {
        // Studio already saved the text mode. Read it back without issuing a competing PATCH.
        setIconOnly(false)
        refreshAfterStudioChange()
    }

    func refreshAfterStudioChange() {
        if inFlightForce { pendingRegular = true } else { refresh(forceBackend: false) }
    }

    func setMenuBarMode(_ mode: String) {
        setIconOnly(mode == "icon")
        guard mode != "icon", dashboard?.menu_bar_mode != mode else { return }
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

        let path = forceBackend ? "refresh" : "dashboard"
        var req = URLRequest(url: NocapEndpoint.api("\(path)?lang=\(prefersKorean ? "ko" : "en")"),
                             cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: forceBackend ? 60 : 12)
        req.httpMethod = forceBackend ? "POST" : "GET"
        if !forceBackend { cache.applyHeaders(for: "dashboard", to: &req) }

        NocapEndpoint.session.dataTask(with: req) { [weak self] data, resp, err in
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
                        let recovered = self.errorText != nil
                        if recovered { self.errorText = nil }
                        if recovered || self.dashboard?.menu_bar_mode == "urgent_reset" || self.hasElapsedQuotaWindow() { self.onStatusChange?() }
                    case .updated(let decoded):
                        self.applyDashboard(decoded)
                    case .failed(let error):
                        self.dashboardFailures += 1
                        if isDaemonDownConnectionError(error ?? err) {
                            self.clearActiveBotRunsForDaemonDown(notifyStatus: false)
                        }
                        if self.dashboardFailures >= self.failureLimit {
                            self.clearActiveBotRunsForDaemonDown(notifyStatus: false)
                            self.keepAwakeForBankedRedeem = false; self.hasArmedBankedRedeem = false; self.publishKeepAwake()
                        }
                        if let nsErr = err as NSError? {
                            let message = error?.localizedDescription ?? nsErr.localizedDescription
                            if self.errorText != message { self.errorText = message }
                            if !forceBackend || nsErr.code != NSURLErrorTimedOut { self.onConnectionLost?() }
                        } else {
                            let message = t("응답을 읽을 수 없습니다.", "Parse error")
                            if self.errorText != message { self.errorText = message }
                        }
                        self.onStatusChange?()
                    }
                } else {
                    self.cache.invalidate("dashboard")
                }
                if followUp { self.refresh(forceBackend: false) }
            }
        }.resume()
    }
}

// MARK: - Menu bar template image

func statusBarSummary(channels: String, approvals: Int, interrupted: Int = 0,
                      botsRunning: Int = 0, needsYou: Int = 0) -> String {
    "nocap · \(channels)"
        + (approvals > 0 ? t(" · 승인 대기 \(approvals)건", " · \(approvals) awaiting approval") : "")
        + (interrupted > 0 ? t(" · 중단 \(interrupted)건", " · \(interrupted) interrupted") : "")
        + (botsRunning > 0 ? t(" · 봇 \(botsRunning)개 실행 중", " · \(botsRunning) bot running") : "")
        + (needsYou > 0 ? t(" · 확인 필요 \(needsYou)건", " · \(needsYou) needs you") : "")
}

private struct MenuBarGauge: Equatable {
    let percentages: [Double?]
    let hasApprovals: Bool
    let hasInterrupted: Bool
    var levels: [Int] { percentages.map { litSegments($0, count: 5) } }

    func looksDifferent(from other: MenuBarGauge?) -> Bool {
        guard let other else { return true }
        return hasApprovals != other.hasApprovals || hasInterrupted != other.hasInterrupted || levels != other.levels
    }

    init(dashboard: TRDashboard?, hasApprovals: Bool, hasInterrupted: Bool = false, now: Date = Date()) {
        self.hasApprovals = hasApprovals
        self.hasInterrupted = hasInterrupted
        percentages = MixerChannel.allCases.map { channel in dashboard.flatMap { channel.remaining(in: $0, now: now) } }
    }

    var summary: String {
        zip(MixerChannel.allCases, percentages).map { channel, percent in
            "\(channel.code) \(percent.map { "\(quotaNumber($0))%" } ?? "—")"
        }.joined(separator: "  ")
    }

    func image() -> NSImage {
        // Whole-point rectangles stay aligned at both 1× and 2×. Leave a separate gutter for status marks.
        let hasIndicator = hasApprovals || hasInterrupted
        let image = NSImage(size: NSSize(width: 18, height: 16), flipped: false) { _ in
            for (index, level) in levels.enumerated() {
                let x = hasIndicator ? index * 5 : 1 + index * 6
                for step in 0..<5 {
                    NSColor.black.withAlphaComponent(step < level ? 1 : 0.28).setFill()
                    NSRect(x: x, y: 1 + step * 3, width: 4, height: 2).fill()
                }
            }
            if hasApprovals {
                NSColor.black.setFill()
                NSBezierPath(ovalIn: NSRect(x: 15, y: 12, width: 3, height: 3)).fill()
            }
            if hasInterrupted {
                let y = hasApprovals ? 6 : 11
                NSColor.black.withAlphaComponent(0.72).setFill()
                NSRect(x: 15, y: y, width: 1, height: 4).fill()
                NSRect(x: 17, y: y, width: 1, height: 4).fill()
            }
            return true
        }
        image.isTemplate = true
        return image
    }
}

// MARK: - MenuBarPopoverView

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

private let mixerOrange = Color(red: 1, green: 0.39, blue: 0.08)

private struct SegmentedMeter: View {
    let label: String
    let percent: Double?
    var reset: Date?
    var now: Date?

    var body: some View {
        let isResetting = if let reset, let now { reset <= now && (percent ?? 0) < 99 } else { false }
        let effective = isResetting ? 100.0 : percent
        let value = isResetting ? t("리셋", "RST") : (effective.map { "\(quotaNumber($0))%" } ?? "—")
        let lit = litSegments(effective, count: 16)
        let barColor = isResetting ? NocapPalette.green.opacity(0.65) : quotaBarColor(effective)
        HStack(spacing: 6) {
            Text(label).foregroundStyle(.secondary).frame(width: 16, alignment: .leading)
            HStack(spacing: 2) {
                ForEach(0..<16, id: \.self) { step in
                    Rectangle().fill(step < lit ? barColor : Color.primary.opacity(0.11))
                }
            }.frame(height: 7)
            Text(value).foregroundStyle(isResetting ? NocapPalette.green : Color.primary).frame(width: 34, alignment: .trailing)
            if let now {
                let hours = reset.map { $0.timeIntervalSince(now) / 3600 } ?? 0
                Text(isResetting ? t("리셋", "reset") : (hours > 0 ? formatShortDurationHours(hours) : "—"))
                    .foregroundStyle(isResetting ? NocapPalette.green : .secondary).frame(width: 49, alignment: .trailing)
            }
        }
        .font(.system(size: 11, weight: .semibold, design: .monospaced))
        .monospacedDigit()
        .accessibilityElement(children: .combine)
    }
}

private struct AccountPopoverRow: View {
    let acc: TRAccount
    let threshold: Int
    let recommended: Bool
    let now: Date
    let activation: AccountSwitch?
    let onSwitch, onTap: () -> Void
    @AppStorage("nocap-privacy") private var privacyMode = false

    private var feedback: AccountSwitch? { activation?.accountID == acc.id ? activation : nil }

    @ViewBuilder private var action: some View {
        if case .switching = feedback {
            ProgressView().controlSize(.small).accessibilityLabel(t("전환 중", "Switching"))
        } else if case .succeeded = feedback {
            Label(t("전환됨", "Switched"), systemImage: "checkmark").foregroundStyle(NocapPalette.green)
        } else if acc.is_active_local == true {
            Text(t("사용 중", "In use")).foregroundStyle(NocapPalette.green)
                .padding(.horizontal, 5).padding(.vertical, 2)
                .background(NocapPalette.green.opacity(0.12), in: RoundedRectangle(cornerRadius: 3))
        } else if acc.canSwitch {
            Button(t("전환", "Switch"), action: onSwitch).buttonStyle(.bordered).controlSize(.small)
                .disabled(activation?.inProgress == true)
                .help(t("이 Mac에서 \(acc.provider.capitalized)에 이 계정 사용", "Use this account locally for \(acc.provider.capitalized)"))
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Button(action: onTap) {
                    HStack(spacing: 5) {
                        if recommended {
                            Image(systemName: "play.fill").font(.system(size: 8)).foregroundStyle(mixerOrange)
                                .accessibilityLabel(t("추천", "Recommended"))
                        }
                        Text(privacyMode ? t("\(providerShortCode(acc.provider)) 계정", "\(providerShortCode(acc.provider)) Account") : nativeDisplayText(acc.label)).font(.system(size: 12, weight: .semibold)).lineLimit(1)
                        Text(acc.enabled ? acc.token_estimate.tier_label : t("꺼짐", "Off")).foregroundStyle(.secondary).lineLimit(1)
                        if !acc.banked_resets.isEmpty { Text(t("리셋권 +\(acc.banked_resets.count)", "+\(acc.banked_resets.count) BR")).fixedSize() }
                        Spacer(minLength: 0)
                    }.contentShape(Rectangle())
                }.buttonStyle(.plain).help(t("스튜디오 열기", "Open Studio"))
                action.fixedSize()
            }
            let pair = acc.primaryWindows(at: now, threshold: threshold)
            SegmentedMeter(label: "5H", percent: pair.session?.remaining_percent,
                           reset: parseISO8601Date(pair.session?.resets_at), now: now)
                .help(acc.isWeeklyOnly ? t("주간 한도만 적용", "Weekly limit only") : t("세션 잔여량", "Session remaining"))
            SegmentedMeter(label: "7D", percent: pair.weekly?.remaining_percent,
                           reset: parseISO8601Date(pair.weekly?.resets_at), now: now)
                .help(t("주간 잔여량", "Weekly remaining"))
            if case .failed(_, let message) = feedback {
                Text(nativeDisplayText(message)).foregroundStyle(NocapPalette.red).fixedSize(horizontal: false, vertical: true)
            } else if case .succeeded(_, let note?) = feedback, !note.isEmpty {
                Text(nativeDisplayText(note)).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
        }
        .font(.system(size: 10, weight: .semibold, design: .monospaced))
        .padding(.horizontal, 18).padding(.vertical, 10)
        .background(Color.primary.opacity(0.035))
    }
}

private struct ChannelHeader: View {
    let channel: MixerChannel
    let accounts: [TRAccount]
    let threshold: Int
    let now: Date
    let isNext, expanded: Bool
    let toggle: () -> Void

    var body: some View {
        let enabled = accounts.filter(\.enabled).map { $0.primaryWindows(at: now, threshold: threshold) }
        Button(action: toggle) {
            HStack(spacing: 10) {
                VStack(alignment: .leading, spacing: 4) {
                    HStack(alignment: .firstTextBaseline, spacing: 5) {
                        Text(channel.number).font(.system(size: 11, weight: .medium, design: .monospaced)).foregroundStyle(.secondary)
                        Text(channel.code).font(.system(size: 15, weight: .bold, design: .monospaced))
                    }
                    if isNext {
                        Text(t("▶ 다음", "▶ NEXT")).font(.system(size: 10, weight: .heavy, design: .monospaced))
                            .foregroundStyle(.black).padding(.horizontal, 4).padding(.vertical, 1)
                            .background(mixerOrange, in: RoundedRectangle(cornerRadius: 2))
                    } else {
                        Text(accounts.isEmpty ? t("없음", "EMPTY") : t("계정 \(accounts.count)개", "\(accounts.count) ACCT\(accounts.count == 1 ? "" : "S")"))
                            .font(.system(size: 10, weight: .medium, design: .monospaced)).foregroundStyle(.secondary)
                    }
                }.frame(width: 62, alignment: .leading)
                VStack(spacing: 6) {
                    SegmentedMeter(label: "5H", percent: meanPercent(enabled.compactMap { $0.session?.displayedRemaining(at: now) }))
                    SegmentedMeter(label: "7D", percent: meanPercent(enabled.compactMap { $0.weekly?.displayedRemaining(at: now) }))
                }
                Image(systemName: expanded ? "chevron.down" : "chevron.right")
                    .font(.system(size: 10, weight: .semibold)).foregroundStyle(.secondary).frame(width: 10)
            }.frame(height: 55).padding(.horizontal, 14).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityValue(expanded ? t("펼침", "Expanded") : t("접힘", "Collapsed"))
        .help(t("\(channel.rawValue.capitalized) · 활성화된 계정의 평균 잔여량", "\(channel.rawValue.capitalized) · Average remaining across enabled accounts"))
    }
}

private struct RecoveryStrip: View {
    let dashboard: TRDashboard
    let now: Date

    private func track(_ events: [Recovery]) -> some View {
        Canvas { context, size in
            let width = size.width - 8
            let mid = size.height / 2
            for tick in 0...6 {
                let x = (4 + CGFloat(tick) * width / 6).rounded()
                let rect = CGRect(x: x, y: mid - 4, width: 1, height: 8)
                context.fill(Path(rect), with: .color(.primary.opacity(0.25)))
            }
            context.fill(Path(CGRect(x: 4, y: mid, width: width, height: 1)), with: .color(.primary.opacity(0.16)))
            for event in events {
                let x = (4 + width * event.hours / 6).rounded()
                let rect = CGRect(x: x - 3, y: event.weekly ? mid : mid - 6, width: 6, height: 6)
                context.fill(event.weekly ? Path(rect) : Path(ellipseIn: rect),
                             with: .color(event.weekly ? NocapPalette.blue : mixerOrange))
            }
        }.frame(height: 14)
    }

    var body: some View {
        VStack(spacing: 3) {
            HStack(spacing: 5) {
                Text(t("향후 6시간 리셋", "NEXT 6H RECOVERY")).fontWeight(.bold)
                Spacer()
                Circle().fill(mixerOrange).frame(width: 6, height: 6)
                Text("5H")
                Rectangle().fill(NocapPalette.blue).frame(width: 6, height: 6).padding(.leading, 5)
                Text("7D")
            }.padding(.bottom, 3)
            ForEach(MixerChannel.allCases, id: \.self) { channel in
                let events = Recovery.upcoming(channel.accounts(in: dashboard), now: now, threshold: dashboard.poolThreshold)
                let detail = events.isEmpty ? t("향후 6시간 내 리셋 없음", "No resets in the next 6 hours") : events.map(\.label).joined(separator: " · ")
                HStack(spacing: 8) {
                    Text(channel.code).foregroundStyle(.secondary)
                    track(events)
                    Text(events.first?.label ?? "—").frame(width: 62, alignment: .trailing)
                }
                .help(detail)
                .accessibilityElement(children: .ignore)
                .accessibilityLabel("\(channel.code) · \(detail)")
            }
        }
        .font(.system(size: 10, weight: .medium, design: .monospaced))
        .padding(.horizontal, 14).padding(.vertical, 11)
        .background(Color.primary.opacity(0.04))
    }
}

private struct RunningPill: View {
    let count: Int
    let waiting: Bool

    var body: some View {
        HStack(spacing: 5) {
            HStack(spacing: 2) {
                ForEach(0..<2, id: \.self) { _ in
                    VStack(spacing: 2) {
                        Circle().frame(width: 3, height: 3)
                        Circle().frame(width: 3, height: 3)
                    }
                }
            }.foregroundStyle(.white.opacity(0.35)).accessibilityHidden(true)
            Circle().fill(count > 0 ? Color.mint : .gray).frame(width: 6, height: 6)
            Text(t("\(count)개 실행 중", "\(count) running"))
            if waiting { Text("◆").foregroundStyle(mixerOrange).accessibilityLabel(t("승인 대기 중", "Approvals waiting")) }
        }
        .font(.system(size: 10, weight: .semibold, design: .monospaced))
        .foregroundStyle(.white).padding(.horizontal, 8).frame(height: 21)
        .background(Color(white: 0.16), in: Capsule())
        .overlay(Capsule().stroke(Color.secondary.opacity(0.28)))
    }
}

private struct ApprovalQueue: View {
    let threads: [PendingApprovalThread]
    let count: Int
    let onOpenThread: (String) -> Void
    @AppStorage("nocap-privacy") private var privacyMode = false

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 5) {
                Text("◆").foregroundStyle(mixerOrange)
                Text(t("승인 대기 \(count)건", count == 1 ? "1 approval waiting" : "\(count) approvals waiting"))
            }.font(.system(size: 12, weight: .semibold)).padding(.horizontal, 14)
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(threads) { thread in
                        Button { onOpenThread(thread.id) } label: {
                            HStack(spacing: 8) {
                                Text(MixerChannel(rawValue: thread.provider)?.code ?? "AI")
                                    .padding(.vertical, 2).frame(width: 32)
                                    .background(providerColor(thread.provider).opacity(0.2), in: RoundedRectangle(cornerRadius: 3))
                                let code = MixerChannel(rawValue: thread.provider)?.code ?? "AI"
                                Text(privacyMode ? t("\(code) 승인", "\(code) Approval") : maskedEmails(thread.title))
                                    .font(.system(size: 12, weight: .medium)).lineLimit(1).truncationMode(.tail)
                                Spacer(minLength: 0)
                                Text("\(thread.count)").fixedSize()
                                Image(systemName: "chevron.right").foregroundStyle(.secondary)
                            }
                            .font(.system(size: 10, weight: .bold, design: .monospaced))
                            .frame(height: 26).padding(.horizontal, 14).contentShape(Rectangle())
                        }.buttonStyle(.plain)
                    }
                }
            }.frame(height: CGFloat(min(threads.count, 3)) * 26)
        }.padding(.vertical, 7).background(mixerOrange.opacity(0.12))
    }
}

private struct BotRunningPill: View {
    let count: Int
    let needsYou: Bool

    var body: some View {
        HStack(spacing: 4) {
            Circle()
                .fill(count > 0 ? Color.mint : mixerOrange)
                .frame(width: 5, height: 5)
            Text(count > 0 ? t("봇 \(count)개", "\(count) bot") : t("봇", "BOT"))
            if needsYou { Text("◆").foregroundStyle(mixerOrange).accessibilityLabel(t("확인 대기 중", "Needs You waiting")) }
        }
        .font(.system(size: 10, weight: .semibold, design: .monospaced))
        .lineLimit(1)
        .fixedSize()
        .foregroundStyle(.white).padding(.horizontal, 7).frame(height: 21)
        .background(Color(white: 0.16), in: Capsule())
        .overlay(Capsule().stroke((needsYou ? mixerOrange : Color.secondary).opacity(0.35)))
    }
}

private struct NeedsYouQueue: View {
    let items: [TRNeedsYouItem]
    let count: Int
    let onOpenBots: (String, String?) -> Void
    @AppStorage("nocap-privacy") private var privacyMode = false

    var body: some View {
        let visibleItems = items.filter { !$0.id.isEmpty }
        VStack(alignment: .leading, spacing: 2) {
            Button { onOpenBots("needs_you", nil) } label: {
                HStack(spacing: 5) {
                    Text("◆").foregroundStyle(mixerOrange)
                    Text(t("확인이 필요한 봇 \(count)개", count == 1 ? "1 bot Needs You" : "\(count) bots Need You"))
                    Spacer(minLength: 0)
                    Text(t("받은 편지함", "INBOX"))
                        .font(.system(size: 9, weight: .bold, design: .monospaced))
                        .foregroundStyle(.secondary)
                    if visibleItems.isEmpty {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 10, weight: .bold))
                            .foregroundStyle(.secondary)
                    }
                }
                .font(.system(size: 12, weight: .semibold))
                .padding(.horizontal, 14)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(t("스튜디오에서 확인이 필요한 봇 작업 열기", "Open Bots Needs You inbox in Studio"))
            if !visibleItems.isEmpty {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(visibleItems) { item in
                            Button { onOpenBots("needs_you", item.id) } label: {
                                HStack(spacing: 8) {
                                    Text(item.providerCode)
                                        .padding(.vertical, 2).frame(width: 32)
                                        .background(providerColor(item.normalizedProvider).opacity(0.2), in: RoundedRectangle(cornerRadius: 3))
                                    Text(item.displayTitle(privacyMode: privacyMode))
                                        .font(.system(size: 12, weight: .medium)).lineLimit(1).truncationMode(.tail)
                                    Spacer(minLength: 0)
                                    Image(systemName: "chevron.right").foregroundStyle(.secondary)
                                }
                                .font(.system(size: 10, weight: .bold, design: .monospaced))
                                .frame(height: 26).padding(.horizontal, 14).contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .help(t("스튜디오에서 봇 작업 검토", "Review Needs You item in Studio"))
                        }
                    }
                }.frame(height: CGFloat(min(visibleItems.count, 3)) * 26)
            }
        }.padding(.vertical, 7).background(mixerOrange.opacity(0.12))
    }
}

private struct InterruptedQueue: View {
    let threads: [InterruptedThread]
    let count: Int
    let onOpenThread: (String) -> Void
    @AppStorage("nocap-privacy") private var privacyMode = false

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 5) {
                Image(systemName: "pause.circle.fill")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(NocapPalette.amber)
                Text(t("중단된 세션 \(count)개", count == 1 ? "1 interrupted session" : "\(count) interrupted sessions"))
                Spacer(minLength: 0)
                Text(t("검토", "REVIEW"))
                    .font(.system(size: 9, weight: .bold, design: .monospaced))
                    .foregroundStyle(.secondary)
            }.font(.system(size: 12, weight: .semibold)).padding(.horizontal, 14)
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(threads) { thread in
                        let code = MixerChannel(rawValue: thread.provider)?.code ?? "AI"
                        Button { onOpenThread(thread.id) } label: {
                            HStack(spacing: 8) {
                                Text(code)
                                    .padding(.vertical, 2).frame(width: 32)
                                    .background(providerColor(thread.provider).opacity(0.2), in: RoundedRectangle(cornerRadius: 3))
                                Text(privacyMode ? t("\(code) 세션", "\(code) Session") : maskedEmails(thread.title))
                                    .font(.system(size: 12, weight: .medium)).lineLimit(1).truncationMode(.tail)
                                Spacer(minLength: 0)
                                Text(thread.reasonLabel).foregroundStyle(.secondary).fixedSize()
                                Image(systemName: "chevron.right").foregroundStyle(.secondary)
                            }
                            .font(.system(size: 10, weight: .bold, design: .monospaced))
                            .frame(height: 26).padding(.horizontal, 14).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help(t("스튜디오에서 복구 카드 열기", "Open recovery card in Studio"))
                    }
                }
            }.frame(height: CGFloat(min(threads.count, 3)) * 26)
        }.padding(.vertical, 7).background(NocapPalette.amber.opacity(0.10))
    }
}

private struct MixerSettings: View {
    @ObservedObject var store: RadarStore
    let onOpenSettings, onOpenBrowser, onOpenPairing, onCheckUpdates: () -> Void
    private var remoteIsOn: Bool { store.remote?.enabled == true || store.remote?.desired_enabled == true }

    var body: some View {
        VStack(alignment: .leading, spacing: 9) {
            HStack {
                Text(t("메뉴 막대", "Menu bar"))
                Spacer()
                Picker(t("메뉴 막대", "Menu bar"), selection: Binding(get: {
                    let mode = store.menuBarMode
                    return mode == "top" ? "cook_first" : mode
                }, set: store.setMenuBarMode)) {
                    Text(t("전체 잔여율", "Overall %")).tag("overall")
                    Text(t("제공사별", "Providers")).tag("providers")
                    Text(t("1순위 계정", "Top account")).tag("cook_first")
                    Text(t("리셋 타이머", "Reset timer")).tag("urgent_reset")
                    Text(t("아이콘만", "Icon only")).tag("icon")
                }.labelsHidden().frame(width: 134)
            }
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(t("모바일 원격 접속", "Mobile Remote"))
                    Text(store.remoteBusy ? t("처리 중…", "Working…") : remoteStatusSummary(store.remote))
                        .font(.system(size: 10, design: .monospaced)).foregroundStyle(.secondary).lineLimit(1)
                }
                Spacer()
                Button(t("페어링…", "Pair…"), action: onOpenPairing)
                Toggle(t("모바일 원격 접속", "Mobile Remote"), isOn: Binding(get: { remoteIsOn }, set: store.setRemoteEnabled))
                    .labelsHidden().disabled(store.remoteBusy || store.remote == nil)
            }
            if remoteIsOn {
                Text(t("원격 접속 중에는 Mac이 잠들지 않습니다. 배터리 사용 중 덮개를 닫으면 잠자기 모드로 전환됩니다.", "Remote keeps your Mac awake. Closing the lid on battery still puts it to sleep."))
                    .font(.system(size: 10)).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Text(t("로그인 시 실행", "Launch at Login"))
                Spacer()
                Toggle(t("로그인 시 실행", "Launch at Login"), isOn: Binding(get: { store.launchAtLogin }, set: store.setLaunchAtLogin))
                    .labelsHidden().disabled(store.setupBusy)
            }
            HStack {
                if store.isUpdating {
                    ProgressView().controlSize(.small)
                    Text(t("업데이트 중…", "Updating…"))
                } else if store.updateReady {
                    Text(t("재시작 중…", "Restarting…"))
                } else if store.updateAvailable {
                    let version = store.updateVersionLabel
                    Button(t(version.map { "\($0) 업데이트" } ?? "업데이트", version.map { "Update to \($0)" } ?? "Update")) { store.applyUpdate() }
                } else {
                    Button(t("업데이트 확인…", "Check for Updates…"), action: onCheckUpdates)
                }
                Spacer()
                Button(t("브라우저", "Browser"), action: onOpenBrowser)
                Button(t("설정…", "Settings…"), action: onOpenSettings).help(t("스튜디오 설정 (⌘,)", "Studio settings (⌘,)"))
            }
            if let error = store.updateError, !error.isEmpty {
                let message = nativeDisplayText(error)
                Text(message).foregroundStyle(NocapPalette.red).lineLimit(4).fixedSize(horizontal: false, vertical: true).help(message)
            }
        }
        .toggleStyle(.switch).controlSize(.small).font(.system(size: 11, weight: .medium))
        .padding(.horizontal, 14).padding(.vertical, 11)
    }
}

struct MenuBarPopoverView: View {
    @ObservedObject var store: RadarStore
    let onOpenWindow, onOpenNotifications, onOpenSettings, onOpenBrowser, onOpenPairing, onCheckUpdates, onQuit, onStopServer: () -> Void
    let onOpenThread: (String) -> Void
    var onOpenBots: (String, String?) -> Void = { _, _ in }
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage("nocap-lang") private var language = "en"
    @State private var expanded: MixerChannel?
    @State private var showSettings = false
    @State private var mixerHeight: CGFloat = 260

    private var surface: Color {
        colorScheme == .dark ? Color(red: 0.125, green: 0.122, blue: 0.115) : Color(red: 0.965, green: 0.958, blue: 0.936)
    }

    private var header: some View {
        let unread = store.dashboard?.unread_notifications_count ?? 0
        return HStack(spacing: 6) {
            NocapLogoBadge()
            Text("nocap").font(.system(size: 14, weight: .bold)).lineLimit(1).fixedSize()
            TimelineView(.everyMinute) { context in
                if let percent = store.dashboard.flatMap({ computeOverallRemainingPercent($0, now: context.date) }) {
                    Text("\(percent)%").font(.system(size: 11, weight: .medium, design: .monospaced)).foregroundStyle(.secondary).lineLimit(1).fixedSize()
                }
            }
            Spacer(minLength: 0)
            if store.activeBotRunCount > 0 || store.needsYouCount > 0 {
                Button {
                    onOpenBots(store.needsYouCount > 0 ? "needs_you" : "bots", nil)
                } label: {
                    BotRunningPill(count: store.activeBotRunCount, needsYou: store.needsYouCount > 0)
                }
                .help(store.needsYouCount > 0 ? t("확인이 필요한 봇 작업 열기", "Open Bots Needs You inbox") : t("봇 목록 열기", "Open Bots fleet"))
            }
            RunningPill(count: store.runningAgentCount, waiting: store.pendingApprovalCount > 0).fixedSize()
            Button(action: onOpenNotifications) {
                Image(systemName: unread > 0 ? "bell.badge.fill" : "bell")
                    .foregroundStyle(unread > 0 ? NocapPalette.red : Color.primary).frame(width: 20, height: 24)
            }
            .help(t("알림 기록 (읽지 않음 \(unread)개)", "Notification history (\(unread) unread)"))
            .accessibilityLabel(t("알림 기록, 읽지 않음 \(unread)개", "Notification history, \(unread) unread"))
            Button {
                store.refresh(forceBackend: true)
                store.refreshKeepAwakeSignals()
            } label: {
                Group {
                    if store.loading { ProgressView().controlSize(.small) }
                    else { Image(systemName: "arrow.clockwise") }
                }.frame(width: 20, height: 24)
            }.disabled(store.loading).help(t("모두 새로고침", "Refresh all")).accessibilityLabel(t("모두 새로고침", "Refresh all"))
        }
        .buttonStyle(.plain).font(.system(size: 12, weight: .medium))
        .padding(.horizontal, 14).frame(height: 45)
    }

    private func warning(_ message: String, color: Color = NocapPalette.red) -> some View {
        let text = nativeDisplayText(message)
        return HStack(spacing: 7) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(color)
            Text(text).font(.system(size: 11, weight: .medium)).lineLimit(2)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 14).padding(.vertical, 7).background(color.opacity(0.11)).help(text)
    }

    @ViewBuilder private var warnings: some View {
        if store.notificationAuthDenied {
            Button {
                if let url = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension") {
                    NSWorkspace.shared.open(url)
                }
            } label: {
                warning(t("macOS 알림 꺼짐 · 시스템 설정 열기", "macOS notifications off — Open System Settings"), color: NocapPalette.amber)
            }.buttonStyle(.plain)
        }
        if let message = store.errorText { warning(message) }
        if store.activityUnavailable { warning(t("에이전트 활동을 확인할 수 없습니다. 새로고침하여 승인 요청을 확인하세요.", "Agent activity unavailable. Refresh to check approvals.")) }
        if case .failed(let id, let message) = store.accountSwitch,
           let account = store.dashboard?.accounts.first(where: { $0.id == id }), account.provider != expanded?.rawValue {
            warning(t("\(account.provider.capitalized) 전환 실패 · \(message)", "\(account.provider.capitalized) switch failed · \(message)"))
        }
        if let message = store.remoteError ?? (store.remote?.enabled == true ? store.remote?.last_error : nil), !message.isEmpty {
            warning(t("모바일 원격 접속 · \(message)", "Mobile Remote · \(message)"))
        }
        if let dash = store.dashboard {
            let incidents = (dash.service_status ?? []).filter { $0.indicator != "none" && $0.indicator != "unknown" }
            if let first = incidents.first {
                Button {
                    if let url = URL(string: first.url), url.scheme == "https" || url.scheme == "http" { NSWorkspace.shared.open(url) }
                } label: {
                    warning(incidents.map { "\($0.name) · \($0.description)" }.joined(separator: " · "), color: NocapPalette.amber)
                }.buttonStyle(.plain)
            }
            if let redeem = autoRedeemPopoverCopy(dash) {
                let style = autoRedeemBannerStyle(armed: dash.auto_redeem_status?.armed_count ?? 0,
                                                  keepAwake: redeem.keepAwake, recentOutcome: redeem.recentOutcome)
                Button(action: onOpenWindow) {
                    HStack(spacing: 8) {
                        Image(systemName: style.icon).foregroundStyle(style.color)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(redeem.title).font(.system(size: 11, weight: .semibold)).lineLimit(1)
                            Text(redeem.detail).font(.system(size: 10)).foregroundStyle(.secondary).lineLimit(3)
                        }
                        Spacer(minLength: 0)
                    }.padding(.horizontal, 14).padding(.vertical, 7).background(style.color.opacity(0.10))
                }.buttonStyle(.plain).help("\(redeem.title)\n\(redeem.detail)")
            }
        }
    }

    private func mixer(_ dash: TRDashboard, now: Date) -> some View {
        let best = dash.recommendations.first(where: \.isEligible)
        return VStack(spacing: 0) {
            ForEach(MixerChannel.allCases, id: \.self) { channel in
                let accounts = channel.accounts(in: dash)
                let isNext = best?.provider == channel.rawValue
                ChannelHeader(channel: channel, accounts: accounts, threshold: dash.poolThreshold, now: now, isNext: isNext, expanded: expanded == channel) {
                    expanded = expanded == channel ? nil : channel
                }
                if expanded == channel {
                    if accounts.isEmpty {
                        Button(t("스튜디오에서 \(channel.rawValue.capitalized) 연결", "Connect \(channel.rawValue.capitalized) in Studio"), action: onOpenWindow)
                            .buttonStyle(.link).controlSize(.small).padding(.bottom, 10)
                    } else {
                        ForEach(accounts) { account in
                            Divider()
                            AccountPopoverRow(acc: account, threshold: dash.poolThreshold, recommended: isNext && best?.id == account.id, now: now,
                                              activation: store.accountSwitch, onSwitch: {
                                store.activateAccount(provider: channel.rawValue, accountId: account.id)
                            }, onTap: onOpenWindow)
                        }
                    }
                }
                Divider()
            }
            RecoveryStrip(dashboard: dash, now: now)
        }
    }

    private var footer: some View {
        HStack(spacing: 12) {
            Button { showSettings.toggle() } label: {
                HStack(spacing: 5) {
                    Image(systemName: "gearshape")
                    Text(t("설정", "Settings"))
                    Image(systemName: showSettings ? "chevron.down" : "chevron.up").font(.system(size: 9, weight: .bold))
                }.frame(height: 28).contentShape(Rectangle())
            }.accessibilityValue(showSettings ? t("펼침", "Expanded") : t("접힘", "Collapsed"))
            Spacer()
            Menu {
                Button(t("앱만 종료 · 서버 유지", "Quit App and Keep Server Running"), action: onQuit)
                Button(t("서버까지 종료…", "Stop Server and Quit…"), action: onStopServer)
            } label: {
                Text(t("종료", "Quit"))
            }.menuStyle(.borderlessButton).fixedSize()
            Button(action: onOpenWindow) {
                HStack(spacing: 7) {
                    Text(t("스튜디오 열기", "Open Studio"))
                    Image(systemName: "arrow.up.right").font(.system(size: 10, weight: .bold))
                }.foregroundStyle(.black).padding(.horizontal, 13).frame(height: 29)
                    .background(mixerOrange, in: RoundedRectangle(cornerRadius: 5))
            }
        }.buttonStyle(.plain).font(.system(size: 12, weight: .semibold))
            .padding(.horizontal, 14).padding(.vertical, 10)
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            if !store.pendingApprovalThreads.isEmpty {
                ApprovalQueue(threads: store.pendingApprovalThreads, count: store.pendingApprovalCount, onOpenThread: onOpenThread)
                Divider()
            }
            if !store.interruptedThreads.isEmpty {
                InterruptedQueue(threads: store.interruptedThreads, count: store.interruptedCount, onOpenThread: onOpenThread)
                Divider()
            }
            if store.needsYouCount > 0 {
                NeedsYouQueue(items: store.needsYouItems, count: store.needsYouCount, onOpenBots: onOpenBots)
                Divider()
            }
            ScrollView {
                TimelineView(.everyMinute) { context in
                    VStack(spacing: 0) {
                        warnings
                        if let dash = store.dashboard {
                            mixer(dash, now: context.date)
                        } else if store.errorText == nil {
                            Text(t("연결 중…", "Connecting…")).foregroundStyle(.secondary).padding(24)
                        }
                    }
                }
                .frame(maxWidth: .infinity)
                .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { mixerHeight = $0 }
            }
            .frame(height: min(mixerHeight, showSettings ? 280 : 440))
            Divider()
            if showSettings {
                MixerSettings(store: store, onOpenSettings: onOpenSettings, onOpenBrowser: onOpenBrowser,
                              onOpenPairing: onOpenPairing, onCheckUpdates: onCheckUpdates)
                Divider()
            }
            footer
        }
        .id(language)
        .frame(width: 340).fixedSize(horizontal: false, vertical: true)
        .background(surface)
    }
}

// MARK: - BillingSyncController

final class BillingSyncController: NSObject, WKNavigationDelegate, WKUIDelegate, NSWindowDelegate {
    enum Kind { case google, claude(expectedOrgUuid: String?), apiCredit(provider: String) }

    let kind: Kind; let accountId: String; let email: String?; let interactive: Bool
    var onFinished: (([String: Any]?) -> Void)?
    private var expectedOrgUuid: String?, triedGoogleOneFallback = false, redirectedToTarget = false
    private var window: NSWindow?, statusLabel: NSTextField?
    fileprivate private(set) var webView: WKWebView?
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
    private var emailSuffix: String { email.flatMap { $0.isEmpty ? nil : " — \(nativeDisplayText($0))" } ?? "" }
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
    fileprivate var initialBanner: String {
        let em = email.flatMap { $0.isEmpty ? nil : nativeDisplayText($0) }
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
        reloadPage()
        let poll = Timer.scheduledTimer(withTimeInterval: 1.3, repeats: true) { [weak self] _ in self?.inspectCurrentPageIfReady() }
        poll.tolerance = 0.25; pollTimer = poll
    }

    func reloadPage() {
        guard let wv = webView else { return }
        if wv.backForwardList.currentItem != nil { wv.reload() }
        else if let url = URL(string: targetURLString) { wv.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)) }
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
        let task = NocapEndpoint.session.dataTask(with: req) { [weak self] data, resp, _ in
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

    func webPayload(_ result: [String: Any]?) -> [String: Any] {
        var payload = result ?? ["status": "cancelled"]
        payload["account_id"] = accountId
        payload["interactive"] = interactive
        if case .apiCredit = kind {
            payload.removeValue(forKey: "dashboard"); payload.removeValue(forKey: "status_snapshot")
        }
        return payload
    }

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

    fileprivate func handleNotFound(_ obj: [String: Any], limit: Int, message: String) {
        notFoundChecks += 1
        if notFoundChecks >= limit {
            guard interactive else { finish(result: obj); return }
            statusLabel?.stringValue = message
            if case .apiCredit = kind { pollTimer?.fireDate = Date().addingTimeInterval(5) }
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
                        else { self.statusLabel?.stringValue = nativeDisplayText("⚠️ 현재 \(obj["detected_email"] as? String ?? "") 로그인됨 — 우측 상단에서 \(obj["expected_email"] as? String ?? "") 계정을 선택해 주세요") }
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
                        self.statusLabel?.stringValue = nativeDisplayText("⚠️ 다른 Claude 계정(\(det))으로 로그인되어 있습니다 — \(exp) 계정으로 전환해 주세요")
                    case "not_found" where complete:
                        self.handleNotFound(obj, limit: 5, message: "ℹ️ Claude 결제 설정에서 재결제일을 찾지 못했습니다. 구독 정보를 확인해 주세요")
                    default: break
                    }
                }
            }

        case .apiCredit(let provider):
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
              const list=Array.isArray(orgs)?orgs:[];
              const apiOrgs=list.filter(o=>Array.isArray(o?.capabilities)&&o.capabilities.includes('api'));
              const org=apiOrgs.length===1?apiOrgs[0]:list.length===1?list[0]:null;
              if(typeof org?.uuid==='string'&&org.uuid){const p='/api/organizations/'+encodeURIComponent(org.uuid);for(const s of ['/prepaid/credits','/credits','/billing/credits']){const d=await fetchJSON(p+s);if(d&&typeof d==='object'&&Object.keys(d).length){jsonPayload=d;break;}}}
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
                        self.statusLabel?.stringValue = nativeDisplayText("⚠️ 다른 계정(\(obj["detected_email"] as? String ?? "?"))으로 로그인되어 있습니다 — \(obj["expected_email"] as? String ?? self.email ?? self.accountId) 계정으로 전환해 주세요")
                    case "not_found" where complete:
                        self.handleNotFound(obj, limit: 8, message: "ℹ️ 크레딧 잔액을 찾지 못했습니다 — Credit Grants / Billing 화면을 열어두면 자동 인식합니다")
                    default: break
                    }
                }
            }
        }
    }
}

// MARK: - NocapVoiceBridge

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
final class NocapVoiceBridge: NSObject, WKScriptMessageHandler {
    private weak var webView: WKWebView?
    private var engine: AVAudioEngine?, configObserver: NSObjectProtocol?
    private var requestId: String?, sessionId = 0, latestTranscript = ""
    private var hasActiveTranscriber = false, hasTap = false, isStopping = false, finishAutoSend = false
    private var initialStopDeadline: DispatchTime?
    private var recognizer: SFSpeechRecognizer?, request: SFSpeechAudioBufferRecognitionRequest?, task: SFSpeechRecognitionTask?
    private var analyzerCleanup: ((Bool) -> Void)?, silenceTimer, stopDeadline: DispatchWorkItem?
#if NOCAP_KOASR
    private var localRecording: KoASRRecording?
    private var localLease: UUID?
    private var localTask: Task<Void, Never>?
    private var skipLocalOnce = false
#endif

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame, NocapEndpoint.isLocalOrigin(message.frameInfo.securityOrigin),
              let body = message.body as? [String: Any], let action = body["action"] as? String else { return }
        webView = message.webView
        let id = body["requestId"] as? String ?? "", lang = body["lang"] as? String ?? "ko-KR"
        switch action {
        case "start": clearRecognition(); requestId = id; finishAutoSend = body["autoSendOnSilence"] as? Bool ?? false; authorizeAndStart(lang, sessionId)
        case "stop" where id == requestId: stopAndCommit(autoSend: body["autoSend"] as? Bool ?? false)
        case "setAutoSendOnSilence" where id == requestId && !isStopping: finishAutoSend = body["autoSendOnSilence"] as? Bool ?? false; resetSilenceTimer()
        case "cancel" where id == requestId: finish(["type": "cancelled"])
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
        if changed && isStopping, let deadline = initialStopDeadline {
            initialStopDeadline = nil
            // A partial arriving early cannot shorten the original 260 ms wait.
            scheduleStopDeadline(at: max(deadline, .now() + .milliseconds(140)))
        } else if changed && !isStopping {
            resetSilenceTimer()
        }
    }

    private func authorizeAndStart(_ lang: String, _ sid: Int) {
        Task { @MainActor [weak self] in
            guard self?.sessionId == sid else { return }
            let micAllowed = await AVCaptureDevice.requestAccess(for: .audio)
            guard let self, self.sessionId == sid, !self.isStopping else { return }
            guard micAllowed else { self.finish(["type": "error", "code": "not-allowed"]); return }
#if NOCAP_KOASR
            // A verified local model owns the entire Korean/bilingual request.
            // The system recognizer never gets a second copy of this audio.
            if lang == "ko-KR" {
                let useLocal = !self.skipLocalOnce
                self.skipLocalOnce = false
                if useLocal {
                    let lease = await KoASRDecoder.shared.beginRecording()
                    guard self.sessionId == sid, !self.isStopping else {
                        if let lease { await KoASRDecoder.shared.endRecording(lease) }
                        return
                    }
                    if let lease {
                        self.localLease = lease
                        self.beginLocalRecognition(sid)
                        return
                    }
                }
            }
#endif
            if #available(macOS 26.0, *), SpeechTranscriber.isAvailable { await self.beginSpeechAnalyzer(lang, sid); return }
            var status = SFSpeechRecognizer.authorizationStatus()
            if status == .notDetermined {
                status = await withCheckedContinuation { c in SFSpeechRecognizer.requestAuthorization { @Sendable s in c.resume(returning: s) } }
            }
            guard self.sessionId == sid, !self.isStopping else { return }
            guard status == .authorized else { self.finish(["type": "error", "code": "not-allowed"]); return }
            self.beginLegacyRecognition(lang, sid)
        }
    }

#if NOCAP_KOASR
    private func beginLocalRecognition(_ sid: Int) {
        let recording = KoASRRecording()
        let lastSample = OSAllocatedUnfairLock(initialState: TimeInterval.zero)
        let report = meterHandler(sid: sid)
        let tap = recording.makeTap { buffer in
            lastSample.withLock { Self.sampleMeter(buffer, lastSample: &$0, report: report) }
        }
        guard startAudioEngine(sid: sid, tapBlock: tap) else { return }
        localRecording = recording
        hasActiveTranscriber = true
        localTask = Task { @MainActor [weak self] in
            do {
                let transcript = try await recording.transcribe(decode: { samples in
                    try await KoASRDecoder.shared.decode(samples)
                }) { [weak self] text in
                    guard let self, self.sessionId == sid else { return }
                    self.latestTranscript = text
                    self.emitRecognition(["type": "result", "text": text, "isFinal": false])
                }
                guard let self, self.sessionId == sid, self.isStopping else { return }
                self.latestTranscript = transcript.text
                self.finishTranscript(needsReview: transcript.needsReview)
            } catch KoASRError.unconfirmed {
                guard let self, self.sessionId == sid, !Task.isCancelled else { return }
                self.finish(["type": "error", "code": "dictation-interrupted"])
            } catch {
                guard let self, self.sessionId == sid, !Task.isCancelled else { return }
                self.failLocalRecognition()
            }
        }
        emitRecognition(["type": "listening", "engine": "koasr"])
    }

    private func failLocalRecognition() {
        // A failure in mid-utterance is never a successful send. Preserve the
        // visible draft and use system speech on the next microphone press.
        skipLocalOnce = true
        finish(["type": "error", "code": "local-recognition-failed"])
    }
#endif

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
        guard sessionId == sid, !isStopping else { return }
        if locale == nil { locale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: "en-US")) }
        guard sessionId == sid, !isStopping else { return }
        guard let locale else { beginLegacyRecognition(lang, sid); return }
        let transcriber = SpeechTranscriber(locale: locale, transcriptionOptions: [], reportingOptions: [.volatileResults], attributeOptions: [])
        if await AssetInventory.status(forModules: [transcriber]) != .installed {
            guard sessionId == sid, !isStopping else { return }
            do {
                if let req = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
                    guard sessionId == sid, !isStopping else { return }
                    try await req.downloadAndInstall()
                }
            } catch { if sessionId == sid, !isStopping { finish(["type": "error", "code": "unavailable"]) }; return }
        }
        guard sessionId == sid, !isStopping else { return }
        let analyzer = SpeechAnalyzer(modules: [transcriber])
        let targetFormat = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber])
        guard sessionId == sid, !isStopping else { return }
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
        do { try await analyzer.start(inputSequence: stream) }
        catch { if sessionId == sid, !isStopping { finish(["type": "error", "code": "recognition-failed"]) }; return }
        guard sessionId == sid, !isStopping,
              startAudioEngine(sid: sid, tapBlock: Self.analyzerTap(targetFormat: targetFormat, continuation: continuation, report: meterHandler(sid: sid))) else { return }
        emitRecognition(["type": "listening"])
    }

    private func meterHandler(sid: Int) -> @Sendable (Double) -> Void {
        { [weak self] level in DispatchQueue.main.async { guard let self, self.sessionId == sid, !self.isStopping else { return }; self.emitRecognition(["type": "level", "level": level]) } }
    }

    private func startAudioEngine(sid: Int, tapBlock: @escaping AVAudioNodeTapBlock) -> Bool {
        guard sessionId == sid, !isStopping else { return false }
        let eng = AVAudioEngine(); engine = eng
        let input = eng.inputNode, format = input.outputFormat(forBus: 0)
        guard format.channelCount > 0, format.sampleRate > 0 else { finish(["type": "error", "code": "audio-capture"]); return false }
        configObserver = NotificationCenter.default.addObserver(forName: .AVAudioEngineConfigurationChange, object: eng, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.sessionId == sid else { return }
#if NOCAP_KOASR
                if self.localRecording != nil {
                    self.finish(["type": "error", "code": "audio-capture"])
                    return
                }
#endif
                if self.isStopping || !self.latestTranscript.isEmpty { self.finishTranscript() } else { self.finish(["type": "error", "code": "audio-capture"]) }
            }
        }
        input.installTap(onBus: 0, bufferSize: 1024, format: nil, block: tapBlock); hasTap = true
        do { eng.prepare(); try eng.start(); return true } catch { finish(["type": "error", "code": "audio-capture"]); return false }
    }

    private func beginLegacyRecognition(_ lang: String, _ sid: Int) {
        guard sessionId == sid, !isStopping else { return }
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

    private func scheduleSessionWork(_ slot: ReferenceWritableKeyPath<NocapVoiceBridge, DispatchWorkItem?>, at deadline: DispatchTime, _ action: @escaping (NocapVoiceBridge) -> Void) {
        self[keyPath: slot]?.cancel()
        let sid = sessionId
        let item = DispatchWorkItem { [weak self] in if let self, self.sessionId == sid { action(self) } }
        self[keyPath: slot] = item
        DispatchQueue.main.asyncAfter(deadline: deadline, execute: item)
    }
    private func resetSilenceTimer() {
        silenceTimer?.cancel()
        guard finishAutoSend, !isStopping, !latestTranscript.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        scheduleSessionWork(\.silenceTimer, at: .now() + .milliseconds(1400)) { $0.stopAndCommit(autoSend: true) }
    }
    private func scheduleStopDeadline(at deadline: DispatchTime) { scheduleSessionWork(\.stopDeadline, at: deadline) { $0.finishTranscript() } }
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
        isStopping = true; finishAutoSend = autoSend
        silenceTimer?.cancel(); stopInput(gracefulAnalyzer: true)
#if NOCAP_KOASR
        if let localRecording {
            localRecording.finish()
            scheduleSessionWork(\.stopDeadline, at: .now() + .seconds(5)) { $0.failLocalRecognition() }
            return
        }
#endif
        guard hasActiveTranscriber else { finishTranscript(); return }
        let deadline = DispatchTime.now() + .milliseconds(260)
        initialStopDeadline = deadline
        scheduleStopDeadline(at: deadline)
    }
    private func finishTranscript(needsReview: Bool = false) {
        finish(["type": "end", "text": latestTranscript, "autoSend": finishAutoSend && !needsReview, "needsReview": needsReview])
    }
    private func finish(_ event: [String: Any]) { emitRecognition(event); clearRecognition() }
    private func clearRecognition() {
        sessionId += 1; requestId = nil; silenceTimer?.cancel(); silenceTimer = nil; stopDeadline?.cancel(); stopDeadline = nil
        stopInput(gracefulAnalyzer: false); analyzerCleanup = nil; hasActiveTranscriber = false
#if NOCAP_KOASR
        localTask?.cancel()
        localTask = nil
        localRecording?.finish()
        localRecording = nil
        if let lease = localLease {
            localLease = nil
            Task { await KoASRDecoder.shared.endRecording(lease) }
        }
#endif
        task?.cancel(); task = nil; request = nil; recognizer = nil; latestTranscript = ""; isStopping = false; initialStopDeadline = nil
    }
    func stopAll() { if requestId != nil { finish(["type": "cancelled"]) } }
}

// MARK: - WebNavigationDelegate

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

// A replaced sheet can still complete after the next picker opens. Each WebKit
// request owns its reply, and cancellation settles it even if AppKit never calls back.
private final class FolderPickerReply {
    private var handler: ((Any?, String?) -> Void)?

    init(_ handler: @escaping (Any?, String?) -> Void) { self.handler = handler }

    func finish(_ url: URL?) {
        guard let handler else { return }
        self.handler = nil
        if let url { handler(["picked": url.path, "cancelled": false], nil) }
        else { handler(["picked": NSNull(), "cancelled": true], nil) }
    }
}

final class WebNavigationDelegate: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler, WKScriptMessageHandlerWithReply, WKDownloadDelegate {
    private let voiceProxy = LazyVoiceMessageProxy()
    var voiceMessageHandler: WKScriptMessageHandler { voiceProxy }
    func stopVoice() { voiceProxy.stopAll() }

    private var retryCount = 0, retryPending = false, loadGeneration = 0, retryGeneration = 0, healAttempts = 0, backendProblem: String?
    var onViewedSessionsChanged: (() -> Void)?
    private(set) var visibleSessionKeys = Set<String>() {
        didSet { if oldValue != visibleSessionKeys { onViewedSessionsChanged?() } }
    }
    private var folderPicker: (panel: NSOpenPanel, reply: FolderPickerReply)?
    private var activeDownloads: [WKDownload] = [], exportDestinations: [ObjectIdentifier: ExportDestination] = [:], cancelledDownloads = Set<ObjectIdentifier>()

    var checkBackend: ((@escaping (BackendHealth) -> Void) -> Void)?
    var onDashboardFinished, onSyncRequested, onLanguageChanged, onMenuBarModeSaved, onBackendUnreachable: (() -> Void)?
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

    static func isStudioMenuBarMode(_ value: Any?) -> Bool {
        guard let mode = value as? String else { return false }
        return ["overall", "providers", "cook_first", "urgent_reset"].contains(mode)
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame, let originURL = message.frameInfo.request.url, NocapEndpoint.isLocalURL(originURL) else { return }
        let body = message.body as? [String: Any], interactive = body?["interactive"] as? Bool ?? true, email = body?["email"] as? String
        if message.name == "nocapSync", body?["action"] as? String == "visibleSessions" {
            visibleSessionKeys = Set((body?["keys"] as? [String] ?? []).prefix(16))
        } else if message.name == "nocapClaudeBilling" || (message.name == "nocapSync" && body?["action"] as? String == "syncClaudeBilling") {
            guard let id = body?["accountId"] as? String, !id.isEmpty else { return }
            let org = body?["expectedOrgUuid"] as? String
            DispatchQueue.main.async { [weak self] in self?.onBillingRequested?(.claude(expectedOrgUuid: org), id, email, interactive) }
        } else if message.name == "nocapSync", body?["action"] as? String == "setLanguage" {
            if setStudioLanguage(body?["lang"]) { onLanguageChanged?() }
        } else if message.name == "nocapSync", body?["action"] as? String == "setPrivacy" {
            let enabled = body?["enabled"] as? Bool ?? false
            DispatchQueue.main.async { UserDefaults.standard.set(enabled, forKey: "nocap-privacy") }
        } else if message.name == "nocapSync", body?["action"] as? String == "setMenuBarMode" {
            guard Self.isStudioMenuBarMode(body?["mode"]) else { return }
            DispatchQueue.main.async { [weak self] in self?.onMenuBarModeSaved?() }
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

    private static func initialFolderURL(from raw: String?) -> URL {
        let fm = FileManager.default
        if let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty {
            let expanded = (trimmed as NSString).expandingTildeInPath
            if expanded.hasPrefix("/") {
                var candidate = URL(fileURLWithPath: expanded, isDirectory: true)
                while candidate.path.count > 1 {
                    var isDir: ObjCBool = false
                    if fm.fileExists(atPath: candidate.path, isDirectory: &isDir), isDir.boolValue {
                        return candidate
                    }
                    let parent = candidate.deletingLastPathComponent()
                    if parent.path == candidate.path { break }
                    candidate = parent
                }
            }
        }
        return fm.homeDirectoryForCurrentUser
    }

    func cancelFolderPicker() {
        guard let current = folderPicker else { return }
        folderPicker = nil
        current.reply.finish(nil)
        current.panel.cancel(nil)
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage, replyHandler: @escaping (Any?, String?) -> Void) {
        guard message.name == "nocapPickFolder",
              message.frameInfo.isMainFrame,
              let originURL = message.frameInfo.request.url,
              NocapEndpoint.isLocalURL(originURL) else {
            replyHandler(nil, "not_allowed")
            return
        }
        let body = message.body as? [String: Any]
        let initialCwd = body?["initialCwd"] as? String
        let customPrompt = (body?["prompt"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
        DispatchQueue.main.async { [weak self, weak webView = message.webView] in
            guard let self else { replyHandler(nil, "unavailable"); return }
            guard let window = webView?.window, window.isVisible else {
                FolderPickerReply(replyHandler).finish(nil)
                return
            }
            self.cancelFolderPicker()
            let reply = FolderPickerReply(replyHandler)
            let panel = NSOpenPanel()
            panel.canChooseFiles = false
            panel.canChooseDirectories = true
            panel.allowsMultipleSelection = false
            panel.canCreateDirectories = true
            panel.resolvesAliases = true
            panel.prompt = t("폴더 선택", "Choose Folder")
            let msg = (customPrompt?.isEmpty == false) ? customPrompt! : t("작업할 프로젝트 폴더를 선택하세요.", "Choose a project folder.")
            panel.message = msg
            panel.title = msg
            panel.directoryURL = Self.initialFolderURL(from: initialCwd)
            self.folderPicker = (panel, reply)
            panel.beginSheetModal(for: window) { [weak self, weak panel] response in
                let url = response == .OK ? panel?.url : nil
                if self?.folderPicker?.reply === reply { self?.folderPicker = nil }
                reply.finish(url)
            }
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
    func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters, initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping ([URL]?) -> Void) {
        guard frame.isMainFrame && NocapEndpoint.isLocalOrigin(frame.securityOrigin) else { completionHandler(nil); return }
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = parameters.allowsDirectories
        panel.allowsMultipleSelection = parameters.allowsMultipleSelection
        panel.resolvesAliases = true
        if let w = webView.window, w.isVisible {
            panel.beginSheetModal(for: w) { completionHandler($0 == .OK ? panel.urls : nil) }
        } else {
            completionHandler(panel.runModal() == .OK ? panel.urls : nil)
        }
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
                let msg: String = switch health {
                case .portConflict: t("다른 서비스가 4747 포트를 사용 중입니다. nocap을 열려면 해당 포트를 비워 주세요.", "Another service is using port 4747. Free the port to open nocap.")
                case .stale: t("4747 포트에서 nocap 서버가 정상인지 확인하지 못했습니다.", "Could not verify a healthy nocap backend on port 4747.")
                default: t("4747 포트에서 nocap이 시작되기를 기다리는 중입니다.", "Waiting for nocap to start on port 4747.")
                }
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
    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) { visibleSessionKeys.removeAll(); cancelFolderPicker(); voiceProxy.stopAll() }
    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) { visibleSessionKeys.removeAll(); cancelFolderPicker(); voiceProxy.stopAll(); retryCount = 0; loadGeneration &+= 1; loadDashboard(in: webView) }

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

enum PendingWebAction: Equatable {
    case openThread(String), switchAccount(String), newChat, commandPalette, reopenClosedSession, pairing, sessions, notifications, settings(String, checkUpdate: Bool)
    case openSession(TRWebSessionTarget)
    case bots(tab: String, id: String?)
    private func lit(_ s: String) -> String { String(decoding: try! JSONEncoder().encode(s), as: UTF8.self) }
    var script: String {
        if case .reopenClosedSession = self {
            // The listener lives in the lazily mounted sessions view; until its pane grid exists, return false so the queue retries.
            return "(() => { if (typeof window.__nocapOpenView !== 'function') return false; window.__nocapOpenView('sessions'); if (!document.querySelector('.ws-split-grid')) return false; window.dispatchEvent(new CustomEvent('nocap:reopen-closed-session')); return true; })()"
        }
        if case .bots(let tab, let id) = self {
            let idArg = id.flatMap { $0.isEmpty ? nil : lit($0) } ?? "undefined"
            return "typeof window.__nocapOpenBots === 'function' ? (window.__nocapOpenBots(\(lit(tab)), \(idArg)), true) : (typeof window.__nocapOpenView === 'function' ? (window.__nocapOpenView('bots'), true) : false)"
        }
        let (h, a): (String, String) = switch self {
        case .openThread(let id): ("__nocapOpenThread", lit(id))
        case .openSession(let target): ("__nocapOpenSession", "\(lit(target.provider)), \(lit(target.session_id)), \(target.resume_id.map(lit) ?? "undefined")")
        case .switchAccount(let id): ("__nocapSwitchAccount", lit(id))
        case .newChat: ("__nocapNewChat", "")
        case .commandPalette: ("__nocapOpenCommandPalette", "")
        case .pairing: ("__nocapOpenPairing", "")
        case .sessions: ("__nocapOpenView", "'sessions'")
        case .notifications: ("__nocapOpenNotifications", "")
        case .settings(let t, let c): ("__nocapOpenSettings", "\(lit(t)), \(c)")
        case .bots, .reopenClosedSession: ("", "")
        }
        return "typeof window.\(h) === 'function' ? (window.\(h)(\(a)), true) : false"
    }
}

private struct WebActionQueue {
    private var actions: [PendingWebAction] = [], inFlight = false, retries = 0
    mutating func append(_ action: PendingWebAction) { actions.append(action) }
    mutating func beginDelivery() -> PendingWebAction? { guard !inFlight, let a = actions.first else { return nil }; inFlight = true; return a }
    // Keep the queue busy during backoff. Another click must not start a second retry timer.
    mutating func finishDelivery(handled: Bool) -> Bool {
        if !handled && retries < 40 { retries += 1; return false }
        inFlight = false
        retries = 0
        actions.removeFirst()
        return true
    }
    mutating func retryReady() { inFlight = false }
}

// Native banners are scheduled once. Only the page delivery is retried,
// with the current privacy setting and a short lifetime across reloads.
private struct WebNotificationQueue {
    private struct Entry {
        let item: TRPendingNotification
        let expires: Date
        var attempts = 0
    }
    private var pending = [Entry]()
    private var inFlight = Set<String>()

    mutating func append(_ items: [TRPendingNotification], now: Date = Date()) {
        pending.removeAll { entry in
            entry.expires <= now || items.contains { $0.supersedesResetReminder(entry.item) }
        }
        var known = Set(pending.map(\.item.id))
        for item in items where known.insert(item.id).inserted {
            let created = item.created_at_ms.map { Date(timeIntervalSince1970: Double($0) / 1000) } ?? now
            let expires = min(created, now).addingTimeInterval(120)
            if expires > now { pending.append(Entry(item: item, expires: expires)) }
        }
        let keep = Set(TRPendingNotification.currentNotices(pending.map(\.item)).suffix(12).map(\.id))
        pending.removeAll { !keep.contains($0.item.id) }
    }

    mutating func beginDelivery(now: Date = Date()) -> [TRPendingNotification] {
        guard inFlight.isEmpty else { return [] }
        pending.removeAll { $0.expires <= now || $0.attempts >= 12 }
        for i in pending.indices {
            pending[i].attempts += 1
            inFlight.insert(pending[i].item.id)
        }
        return pending.map(\.item)
    }

    mutating func finishDelivery(handled: Bool) {
        let sent = inFlight
        if handled { pending.removeAll { sent.contains($0.item.id) } }
        inFlight.removeAll()
    }
}

// The queue is polled every few seconds. Focus may change several times
// between a completion and delivery, including a quick switch back to nocap.
struct ViewedSessionHistory {
    private var changes: [(time: Int64, keys: Set<String>)] = []
    mutating func record(_ keys: Set<String>, at time: Int64 = Int64(Date().timeIntervalSince1970 * 1000)) {
        guard changes.last?.keys != keys else { return }
        changes.append((time, keys))
        if changes.count > 64 { changes.removeFirst() }
    }
    func shouldDeliver(_ item: TRPendingNotification) -> Bool {
        let keys = item.completionKeys
        guard !keys.isEmpty else { return true }
        let time = item.created_at_ms ?? Int64.max
        return changes.last(where: { $0.time <= time })?.keys.isDisjoint(with: keys) ?? true
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSPopoverDelegate, UNUserNotificationCenterDelegate {
    private struct SilentSyncJob { let kind: BillingSyncController.Kind; let accountId: String; let email: String? }

    private struct NetworkPathSignature: Equatable {
        let status: NWPath.Status
        let interfaces: [String]
        // Switching Wi-Fi networks can change the gateway while keeping the same interface.
        let gateways: Set<NWEndpoint>
    }

    private var statusItem: NSStatusItem!, popover: NSPopover!, lastGauge: MenuBarGauge?, lastStatusSummary: String?
    private var mainWindow: NSWindow?, webView: WKWebView?
    private let webDelegate = WebNavigationDelegate(), store = RadarStore()
    private let backendQueue = DispatchQueue(label: "local.nocap.backend"), backendStateLock = NSLock()
    private let pathMonitor = NWPathMonitor(), pathQueue = DispatchQueue(label: "local.nocap.network-path")
    private var previousPath: NetworkPathSignature?, pendingPathRecovery: DispatchWorkItem?
    private var backendProcess: Process?, isTerminating = false, stoppingServer = false, isUpdateInProgress = false, lastBackendRestart = Date.distantPast, lastUnreachableRecovery = Date.distantPast
    private var notificationTimer, billingSyncTimer, apiCreditSyncTimer: Timer?, notificationInterval: TimeInterval = 0
    private var workspaceObservers: [NSObjectProtocol] = []
    private var isDrainingNotifications = false, isSystemAsleep = false, isScreenAsleep = false, isSessionLocked = false
    private var deferredNotifications = WebNotificationQueue()
    private var viewing = ViewedSessionHistory()
    private var activeSyncs: [String: BillingSyncController] = [:], lastSilentSync: [String: Date] = [:]
    private var silentSyncQueue: [SilentSyncJob] = [], activeSilentSyncKey: String?
    private var suppressReopenUntil = Date.distantPast, pendingActions = WebActionQueue()
    private var pendingReopenWorkItem: DispatchWorkItem?, pendingFocusWorkItems: [DispatchWorkItem] = [], sleepAssertion: NSObjectProtocol?
    // Backend health reports the full Cargo version, including any prerelease suffix.
    private lazy var cachedBundleVersion = (Bundle.main.object(forInfoDictionaryKey: "NocapVersion") as? String)
        ?? (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String)
    private static let apiCreditPairedKey = "nocap.apiCreditWebSyncPairedAccounts", pageZoomKey = "nocap.pageZoom", windowAutosave = "nocap.main"

    private var canUseUserNotifications: Bool { Bundle.main.bundleURL.pathExtension == "app" && Bundle.main.bundleIdentifier != nil }
    private var isUIVisible: Bool {
        resolvedUIVisibility(isPopoverShown: popover?.isShown == true, isWindowVisible: mainWindow?.isVisible == true,
                             isMiniaturized: mainWindow?.isMiniaturized == true,
                             isOccluded: mainWindow?.occlusionState.contains(.visible) != true,
                             keepAwakeForBankedRedeem: store.isKeepAwakeForBankedRedeem)
    }
    private var isSuspended: Bool { isSystemAsleep || isScreenAsleep || isSessionLocked }

#if NOCAP_KOASR
    private var speechWarmth = KoASRDecoder.Warmth()
    private var speechRevision: UInt64 = 0
    private var speechMemorySource: DispatchSourceMemoryPressure?

    private func observeSpeechMemoryPressure() {
        let source = DispatchSource.makeMemoryPressureSource(eventMask: [.normal, .warning, .critical], queue: .main)
        source.setEventHandler { [weak self] in
            guard let self, let event = self.speechMemorySource?.data else { return }
            self.refreshSpeechWarmth(memoryPressure: !event.intersection([.warning, .critical]).isEmpty)
        }
        speechMemorySource = source
        source.activate()
    }

    // A menu-bar launch or opening the popover alone must not load the model.
    // Only prepare the decoder. Audio input stays behind the explicit Start action.
    private func refreshSpeechWarmth(opening: Bool = false, memoryPressure: Bool? = nil) {
        let visible = opening || (!NSApp.isHidden && mainWindow?.isVisible == true && mainWindow?.isMiniaturized == false)
        let next = KoASRDecoder.Warmth(koreanWindow: visible && !isSuspended && prefersKorean,
                                      memoryPressure: memoryPressure ?? speechWarmth.memoryPressure)
        guard next != speechWarmth else { return }
        speechWarmth = next
        speechRevision += 1
        let revision = speechRevision
        Task(priority: .utility) { await KoASRDecoder.shared.updateWarmth(next, revision: revision) }
    }

    func applicationDidHide(_ n: Notification) { refreshSpeechWarmth() }
    func applicationDidUnhide(_ n: Notification) { refreshSpeechWarmth() }
#endif

    func applicationDidFinishLaunching(_ notification: Notification) {
        let background = CommandLine.arguments.contains("--background"), others = otherInstances()
        guard Self.acceptLaunch(background: background, others: others, terminate: { $0.terminate() }) else {
            NSApp.terminate(nil); return
        }
        setupMainMenu(); setupNativeNotifications(); setupStatusBar(); observeWorkspaceLifecycle()
#if NOCAP_KOASR
        observeSpeechMemoryPressure()
#endif
        store.onStatusChange = { [weak self] in self?.updateStatusBar() }
        store.onConnectionLost = { [weak self] in
            guard let self else { return }
            self.backendQueue.async { if Date().timeIntervalSince(self.lastBackendRestart) > 5.0 { self.lastBackendRestart = Date(); self.ensureBackendRunningLocked() } }
        }
        store.onKeepAwakeChange = { [weak self] keep in self?.updateSleepAssertion(keepAwake: keep); self?.refreshAdaptivePolling() }
        store.onUpdatingChange = { [weak self] upd in guard let self else { return }; self.backendStateLock.lock(); self.isUpdateInProgress = upd; self.backendStateLock.unlock() }
        store.onRemoteNeedsPairing = { [weak self] in self?.popover.performClose(nil); self?.enqueueWebAction(.pairing) }
        observeNetworkPath()

        backendQueue.asyncAfter(deadline: .now() + (others.isEmpty ? 0.0 : 0.25)) { [weak self] in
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
        on(NSWorkspace.screensDidSleepNotification) { $0.isScreenAsleep = true; $0.store.refreshActivityBeforeSleep(); $0.refreshAdaptivePolling() }
        on(NSWorkspace.sessionDidResignActiveNotification) { $0.isSessionLocked = true; $0.store.refreshActivityBeforeSleep(); $0.refreshAdaptivePolling() }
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

    private func observeNetworkPath() {
        pathMonitor.pathUpdateHandler = { [weak self] path in
            let signature = NetworkPathSignature(
                status: path.status,
                interfaces: path.availableInterfaces.map { "\($0.name):\($0.type)" }.sorted(),
                gateways: Set(path.gateways)
            )
            DispatchQueue.main.async { [weak self] in self?.handleNetworkPath(signature) }
        }
        pathMonitor.start(queue: pathQueue)
    }

    private func handleNetworkPath(_ signature: NetworkPathSignature) {
        guard !shouldAbortBackendWork(), signature != previousPath else { return }
        previousPath = signature
        pendingPathRecovery?.cancel()
        pendingPathRecovery = nil
        guard signature.status == .satisfied else { return }

        let recovery = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.pendingPathRecovery = nil
            self.postRemoteEnsure()
            // Refresh immediately and again when the tunnel probe completes.
            self.store.fetchRemoteStatus()
        }
        pendingPathRecovery = recovery
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0, execute: recovery)
    }

    private func desiredPollCadence() -> RadarStore.PollCadence {
        resolvedPollCadence(isSystemAsleep: isSystemAsleep, isScreenAsleep: isScreenAsleep, isSessionLocked: isSessionLocked,
                            isUIVisible: isUIVisible, isKeepAwakeNeeded: store.isKeepAwakeNeeded,
                            keepAwakeForBankedRedeem: store.isKeepAwakeForBankedRedeem,
                            hasArmedBankedRedeem: store.isArmedBankedRedeem,
                            hasScheduledBots: store.hasScheduledBots)
    }

    private func refreshAdaptivePolling(immediateIfStale: Bool = false) {
#if NOCAP_KOASR
        refreshSpeechWarmth()
#endif
        viewing.record(viewedSessions)
        store.setPollingCadence(desiredPollCadence(), immediateIfStale: immediateIfStale)
        let target = resolvedNotificationDrainInterval(isSystemAsleep: isSystemAsleep, isScreenAsleep: isScreenAsleep,
                                                       isSessionLocked: isSessionLocked, isUIVisible: isUIVisible)
        if target != notificationInterval {
            notificationInterval = target; notificationTimer?.invalidate(); notificationTimer = nil
            if target > 0 { notificationTimer = makeRecurringTimer(target, tol: target * 0.2) { [weak self] in self?.drainPendingNotifications() } }
        }
    }

    private func updateSleepAssertion(keepAwake: Bool) {
        if keepAwake {
            guard sleepAssertion == nil else { return }
            sleepAssertion = ProcessInfo.processInfo.beginActivity(options: [.idleSystemSleepDisabled],
                reason: "nocap active background task (remote gateway, live turn, active bot run, or expiring banked reset)")
        } else if let a = sleepAssertion { ProcessInfo.processInfo.endActivity(a); sleepAssertion = nil }
    }

    private func postRemoteEnsure() {
        guard let req = NocapEndpoint.jsonRequest("remote/ensure", body: [:], timeout: 30) else { return }
        NocapEndpoint.session.dataTask(with: req) { [weak self] _, _, _ in
            DispatchQueue.main.async {
                guard let self, !self.shouldAbortBackendWork() else { return }
                self.store.fetchRemoteStatus()
            }
        }.resume()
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
                let payload = controller.webPayload(result)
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
                case .apiCredit: jsCb = "__nocapOnApiCreditBalanceSynced"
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
        updateNotificationCategories()
        center.requestAuthorization(options: [.alert, .sound, .badge]) { [weak self] _, _ in
            DispatchQueue.main.async { self?.refreshNotificationAuthStatus() }
        }
    }

    private func updateNotificationCategories() {
        guard canUseUserNotifications else { return }
        UNUserNotificationCenter.current().setNotificationCategories([
            UNNotificationCategory(identifier: "NOCAP_UPDATE", actions: [UNNotificationAction(identifier: "OPEN_UPDATE", title: t("업데이트 설정 열기", "Open Update Settings"), options: [.foreground])], intentIdentifiers: [], options: []),
            UNNotificationCategory(identifier: "NOCAP_SESSION", actions: [UNNotificationAction(identifier: "OPEN_IN_NOCAP", title: t("nocap에서 보기", "View in nocap"), options: [.foreground])], intentIdentifiers: [], options: []),
            UNNotificationCategory(identifier: "NOCAP_FAILOVER", actions: [UNNotificationAction(identifier: "SWITCH_ACCOUNT", title: t("전환할 계정 확인", "Review switch"), options: [.foreground])], intentIdentifiers: [], options: []),
            UNNotificationCategory(identifier: "NOCAP_BOTS", actions: [UNNotificationAction(identifier: "OPEN_BOTS", title: t("봇 열기", "Open Bots"), options: [.foreground])], intentIdentifiers: [], options: [])
        ])
    }

    private func refreshNotificationAuthStatus() {
        guard canUseUserNotifications else { return }
        UNUserNotificationCenter.current().getNotificationSettings { [weak self] settings in
            let denied = settings.authorizationStatus == .denied
                || (settings.authorizationStatus == .authorized && settings.alertStyle == .none)
            DispatchQueue.main.async {
                guard let self, self.store.notificationAuthDenied != denied else { return }
                self.store.notificationAuthDenied = denied
            }
        }
    }

    private func drainPendingNotifications() {
        guard canUseUserNotifications, !isSystemAsleep, !isSessionLocked, !isDrainingNotifications else { return }
        isDrainingNotifications = true
        let req = URLRequest(url: NocapEndpoint.api("notifications/drain"), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 2.0)
        NocapEndpoint.session.dataTask(with: req) { [weak self] data, resp, _ in
            guard (resp as? HTTPURLResponse)?.statusCode == 200, let data else {
                DispatchQueue.main.async { self?.isDrainingNotifications = false }
                return
            }
            let items = data.count <= 2 ? [] : (try? JSONDecoder().decode([TRPendingNotification].self, from: data)) ?? []
            DispatchQueue.main.async {
                guard let self else { return }
                self.isDrainingNotifications = false
                if !items.isEmpty { self.deliverNotifications(TRPendingNotification.currentNotices(items)) }
                self.forwardLiveNotificationsToWebView()
            }
        }.resume()
    }

    static func notificationBatch(_ items: [TRPendingNotification], privacyMode: Bool, accounts: [TRAccount]? = nil)
        -> (requests: [UNNotificationRequest], live: [TRLiveNotification]) {
        var requests: [UNNotificationRequest] = [], live: [TRLiveNotification] = []
        let latestOpenSessions = items.last(where: { $0.action == "open_sessions" })?.id
        for item in items {
            let (title, body) = item.displayText(privacyMode: privacyMode, accounts: accounts)
            let action = item.isAutomaticSwitch ? "open_account_switching" : item.action
            // The page strips the account line again in privacy mode.
            let liveBody = privacyMode && item.isAutomaticSwitch ? "\n" + body : body
            let target = action == "open_session_chat" ? item.session_target.flatMap {
                TRWebSessionTarget(provider: $0.provider, sessionID: $0.session_id, resumeID: $0.resume_id)
            } : nil
            live.append(TRLiveNotification(id: item.id, title: title, body: liveBody, action: action,
                created_at_ms: item.completionKeys.isEmpty ? nil : item.created_at_ms.map(String.init), session_target: target))
            guard item.action != "open_sessions" || item.id == latestOpenSessions else { continue }

            let c = UNMutableNotificationContent()
            c.title = title; c.body = body; c.sound = .default
            c.threadIdentifier = item.threadIdentifier
            var info: [AnyHashable: Any] = ["action": action]
            // Only older servers need the presentation-time fallback.
            if item.created_at_ms == nil && !item.completionKeys.isEmpty { info["completionKeys"] = item.completionKeys }
            if item.action == "open_session_chat", let t = item.session_target {
                info["provider"] = t.provider; info["session_id"] = t.session_id
                for (k, v) in [("resume_id", t.resume_id), ("cwd", t.cwd), ("bundle_id", t.bundle_id), ("deep_link_url", t.deep_link_url), ("claude_profile_dir", t.claude_profile_dir)] {
                    if let v, !v.isEmpty { info[k] = v }
                }
                c.categoryIdentifier = "NOCAP_SESSION"
            } else if item.action == "open_update" { c.categoryIdentifier = "NOCAP_UPDATE" }
            else if Self.switchAccountID(fromAction: item.action) != nil { c.categoryIdentifier = "NOCAP_FAILOVER" }
            else if item.isBotAction { c.categoryIdentifier = "NOCAP_BOTS" }
            c.userInfo = info
            let idx = requests.count
            let trigger = idx == 0 ? nil : UNTimeIntervalNotificationTrigger(timeInterval: Double(idx) * 0.8, repeats: false)
            requests.append(UNNotificationRequest(identifier: item.id, content: c, trigger: trigger))
        }
        return (requests, live)
    }

    private var viewedSessions: Set<String> {
        guard !isSuspended, NSApp.isActive, let window = mainWindow, window.isKeyWindow, !window.isMiniaturized,
              window.isVisible, window.occlusionState.contains(.visible) else { return [] }
        return webDelegate.visibleSessionKeys
    }

    private func notificationBatch(_ items: [TRPendingNotification]) -> (requests: [UNNotificationRequest], live: [TRLiveNotification]) {
        Self.notificationBatch(items, privacyMode: UserDefaults.standard.object(forKey: "nocap-privacy") as? Bool ?? true, accounts: store.dashboard?.accounts)
    }

    private func deliverNotifications(_ incoming: [TRPendingNotification]) {
        viewing.record(viewedSessions)
        let items = incoming.filter(viewing.shouldDeliver)
        guard !items.isEmpty else { return }
        let batch = notificationBatch(items)
        let center = UNUserNotificationCenter.current()
        let replaced = Set(items.filter(\.isAutomaticSwitch).compactMap(\.switchProvider))
        if !replaced.isEmpty {
            let obsolete: (UNNotificationRequest) -> Bool = { request in
                guard let action = request.content.userInfo["action"] as? String else { return false }
                return replaced.contains { action.hasPrefix("switch_account:\($0):") }
            }
            center.getPendingNotificationRequests { center.removePendingNotificationRequests(withIdentifiers: $0.filter(obsolete).map(\.identifier)) }
            center.getDeliveredNotifications { center.removeDeliveredNotifications(withIdentifiers: $0.map(\.request).filter(obsolete).map(\.identifier)) }
        }
        for request in batch.requests { center.add(request, withCompletionHandler: nil) }
        deferredNotifications.append(items)
        if items.contains(where: \.isAutomaticSwitch) { store.refreshAfterStudioChange() }
        else { store.refresh(forceBackend: false) }
        if items.contains(where: \.isBotAction) { store.fetchBotActivity() }
    }

    static func liveNotificationScript(_ live: [TRLiveNotification]) -> String? {
        guard let data = try? JSONEncoder().encode(live), let json = String(data: data, encoding: .utf8) else { return nil }
        return "typeof window.__nocapOnLiveNotifications === 'function' ? (window.__nocapOnLiveNotifications(\(json)), true) : false"
    }

    private func forwardLiveNotificationsToWebView() {
        guard !isSuspended, let webView, !webView.isLoading,
              let url = webView.url, NocapEndpoint.isLocalURL(url) else { return }
        let items = deferredNotifications.beginDelivery()
        guard !items.isEmpty else { return }
        guard let script = Self.liveNotificationScript(notificationBatch(items).live) else {
            deferredNotifications.finishDelivery(handled: false)
            return
        }
        webView.evaluateJavaScript(script) { [weak self] result, _ in
            self?.deferredNotifications.finishDelivery(handled: (result as? Bool) == true)
        }
    }

    private func markNotificationHistoryRead(_ id: String) {
        guard !id.isEmpty, let body = try? JSONSerialization.data(withJSONObject: ["id": id]) else { return }
        var req = URLRequest(url: NocapEndpoint.api("notifications/history/read"), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 2.0)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = body
        NocapEndpoint.session.dataTask(with: req) { [weak self] _, _, _ in
            DispatchQueue.main.async { self?.store.refresh(forceBackend: false) }
        }.resume()
    }

    func userNotificationCenter(_ c: UNUserNotificationCenter, willPresent n: UNNotification, withCompletionHandler h: @escaping (UNNotificationPresentationOptions) -> Void) {
        let keys = n.request.content.userInfo["completionKeys"] as? [String] ?? []
        DispatchQueue.main.async { h(self.viewedSessions.isDisjoint(with: keys) ? [.banner, .list, .sound] : []) }
    }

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
            else if action == "open_account_switching" { self.enqueueWebAction(.settings("autoFailover", checkUpdate: false)); done() }
            else if let accId = Self.switchAccountID(fromAction: action) { self.enqueueWebAction(.switchAccount(accId)); done() }
            else if let tid = Self.threadID(fromAction: action) { self.enqueueWebAction(.openThread(tid)); done() }
            else if let botAction = Self.botWebAction(fromAction: action) { self.enqueueWebAction(botAction); done() }
            else if aid == "OPEN_BOTS" { self.enqueueWebAction(.bots(tab: "bots", id: nil)); done() }
            else if aid == "OPEN_IN_NOCAP" { self.enqueueWebAction(Self.sessionWebAction(info)); done() }
            else if action == "open_sessions" { self.enqueueWebAction(.sessions); done() }
            else { self.openDashboardWindow(); done() }
        }
    }

    private static let tidChars = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_.:")
    static func sessionWebAction(_ info: [AnyHashable: Any]) -> PendingWebAction {
        guard info["action"] as? String == "open_session_chat", let provider = info["provider"] as? String,
              let sessionID = info["session_id"] as? String,
              let target = TRWebSessionTarget(provider: provider, sessionID: sessionID, resumeID: info["resume_id"] as? String)
        else { return .sessions }
        return .openSession(target)
    }
    private static let botIdChars = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_.")
    private static func sanitizedBotTargetID(_ raw: Substring?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.count <= 128, trimmed.unicodeScalars.allSatisfy(botIdChars.contains) else { return nil }
        return trimmed
    }
    static func botWebAction(fromAction a: String) -> PendingWebAction? {
        if a == "open_bots" { return .bots(tab: "bots", id: nil) }
        if a == "bot_needs_you" { return .bots(tab: "needs_you", id: nil) }
        if a.hasPrefix("bot_needs_you:") {
            let rest = a.dropFirst("bot_needs_you:".count)
            let segments = rest.split(separator: ":", omittingEmptySubsequences: true)
            return .bots(tab: "needs_you", id: sanitizedBotTargetID(segments.last))
        }
        if a == "bot_run_done" { return .bots(tab: "bots", id: nil) }
        if a.hasPrefix("bot_run_done:") {
            let rest = a.dropFirst("bot_run_done:".count)
            let segments = rest.split(separator: ":", omittingEmptySubsequences: true)
            return .bots(tab: "bots", id: sanitizedBotTargetID(segments.first))
        }
        return nil
    }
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
        pendingActions.append(action); openDashboardWindow(); runWebHook()
    }

    private func runWebHook() {
        guard let wv = webView, !wv.isLoading, let url = wv.url, NocapEndpoint.isLocalURL(url), let action = pendingActions.beginDelivery() else { return }
        wv.evaluateJavaScript(action.script) { [weak self] res, _ in
            guard let self else { return }
            if self.pendingActions.finishDelivery(handled: (res as? Bool) == true) { self.runWebHook() }
            else {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in
                    self?.pendingActions.retryReady()
                    self?.runWebHook()
                }
            }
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
        NocapEndpoint.session.dataTask(with: req) { [weak self] data, resp, _ in
            let ok = (resp as? HTTPURLResponse).map { (200...299).contains($0.statusCode) } ?? false
            let json = ok ? data.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] } : nil
            let opened = (json?["ok"] as? Bool) == true
            let pid: pid_t? = opened ? (json?["target_pid"] as? NSNumber).map(\.int64Value).flatMap { $0 > 0 ? pid_t(exactly: $0) : nil } : nil
            DispatchQueue.main.async {
                if let pid { self?.focusApps(bundleId: bundleId.isEmpty ? nil : bundleId, pid: pid) }
                else if provider == "claude" && !opened { self?.enqueueWebAction(.sessions) }
                else if !bundleId.isEmpty && provider != "claude" { self?.focusApps(bundleId: bundleId) }
                completion()
            }
        }.resume()
    }

    // MARK: App Lifecycle, Menus & Windows

    func applicationDidResignActive(_ n: Notification) { viewing.record([]) }
    func applicationDidBecomeActive(_ n: Notification) {
        viewing.record(viewedSessions)
        refreshNotificationAuthStatus()
        syncAccessibilityStatus()
        if Date() < suppressReopenUntil {
            pendingReopenWorkItem?.cancel(); pendingReopenWorkItem = nil
            if mainWindow?.isVisible == true { mainWindow?.orderBack(nil) }
        }
    }

    private func syncAccessibilityStatus() {
        if let req = NocapEndpoint.jsonRequest("setup/app-ax", body: ["trusted": AXIsProcessTrusted()]) { NocapEndpoint.session.dataTask(with: req).resume() }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        guard Date() >= suppressReopenUntil else { return false }
        pendingReopenWorkItem?.cancel()
        let w = DispatchWorkItem { [weak self] in guard let self else { return }; self.pendingReopenWorkItem = nil; if Date() >= self.suppressReopenUntil { self.openDashboardWindow() } }
        pendingReopenWorkItem = w; DispatchQueue.main.asyncAfter(deadline: .now() + 0.14, execute: w)
        return false
    }

    func applicationWillTerminate(_ n: Notification) {
#if NOCAP_KOASR
        speechMemorySource?.cancel()
        speechMemorySource = nil
#endif
        // The server owns agent processes and phone connections. Closing the UI detaches only.
        backendStateLock.lock(); isTerminating = true; backendProcess = nil; backendStateLock.unlock()
        pathMonitor.cancel()
        pendingPathRecovery?.cancel(); pendingPathRecovery = nil
        [notificationTimer, billingSyncTimer, apiCreditSyncTimer].forEach { $0?.invalidate() }
        notificationTimer = nil; billingSyncTimer = nil; apiCreditSyncTimer = nil
        store.stopPolling()
        workspaceObservers.forEach { NSWorkspace.shared.notificationCenter.removeObserver($0) }; workspaceObservers.removeAll()
        updateSleepAssertion(keepAwake: false)
        webDelegate.cancelFolderPicker()
        webDelegate.stopVoice()
        ["nocapVoice", "nocapSync", "nocapGoogleBilling", "nocapClaudeBilling", "nocapApiCreditBalance"].forEach {
            webView?.configuration.userContentController.removeScriptMessageHandler(forName: $0)
        }
        webView?.configuration.userContentController.removeScriptMessageHandler(forName: "nocapPickFolder", contentWorld: .page)
        silentSyncQueue.removeAll(); activeSilentSyncKey = nil
        activeSyncs.values.forEach { $0.onFinished = nil; $0.cancel() }; activeSyncs.removeAll()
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
        m.addItem(menu("", [it(t("nocap 정보", "About nocap"), #selector(NSApplication.orderFrontStandardAboutPanel(_:))), it(t("업데이트 확인…", "Check for Updates…"), #selector(checkForUpdatesFromMenu)), sep,
                        it(t("설정…", "Settings…"), #selector(openSettingsFromMenu), ","), sep, it(t("nocap 가리기", "Hide nocap"), #selector(NSApplication.hide(_:)), "h"),
                        it(t("기타 가리기", "Hide Others"), #selector(NSApplication.hideOtherApplications(_:)), "h", [.command, .option]),
                        it(t("모두 보기", "Show All"), #selector(NSApplication.unhideAllApplications(_:))), sep,
                        it(t("서버까지 종료…", "Stop Server and Quit…"), #selector(stopServerAndQuit)),
                        it(t("앱만 종료 · 서버 유지", "Quit App and Keep Server Running"), #selector(NSApplication.terminate(_:)), "q")]))
        m.addItem(menu(t("편집", "Edit"), [it(t("실행 취소", "Undo"), Selector(("undo:")), "z"), it(t("실행 복귀", "Redo"), Selector(("redo:")), "z", [.command, .shift]), sep,
                                it(t("오려두기", "Cut"), #selector(NSText.cut(_:)), "x"), it(t("복사하기", "Copy"), #selector(NSText.copy(_:)), "c"),
                                it(t("붙여넣기", "Paste"), #selector(NSText.paste(_:)), "v"), it(t("모두 선택", "Select All"), #selector(NSText.selectAll(_:)), "a")]))
        m.addItem(menu(t("보기", "View"), [it(t("명령 팔레트…", "Command Palette…"), #selector(commandPaletteFromMenu), "k"), sep,
                                it(t("새 대화", "New Chat"), #selector(newChatFromMenu), "n"),
                                it(t("닫은 세션 다시 열기", "Reopen Closed Session"), #selector(reopenClosedSessionFromMenu), "T", [.command, .shift]), sep,
                                it(t("새로고침", "Reload"), #selector(reloadWebView), "r"), sep,
                                it(t("실제 크기", "Actual Size"), #selector(zoomActualSize), "0"), it(t("확대", "Zoom In"), #selector(zoomIn), "+"),
                                it(t("확대", "Zoom In"), #selector(zoomIn), "=", hidden: true), it(t("축소", "Zoom Out"), #selector(zoomOut), "-"), sep,
                                it(t("전체 화면 전환", "Toggle Full Screen"), #selector(NSWindow.toggleFullScreen(_:)), "f", [.control, .command])]))
        let win = menu(t("윈도우", "Window"), [it(t("윈도우 닫기", "Close Window"), #selector(NSWindow.performClose(_:)), "w"), it(t("최소화", "Minimize"), #selector(NSWindow.performMiniaturize(_:)), "m")])
        m.addItem(win); NSApp.mainMenu = m; NSApp.windowsMenu = win.submenu
    }

    private var menuWebView: WKWebView? {
        guard let key = NSApp.keyWindow, key !== mainWindow else { return webView }
        return (key.delegate as? BillingSyncController)?.webView
    }
    @objc private func reloadWebView() {
        if let key = NSApp.keyWindow, key !== mainWindow {
            (key.delegate as? BillingSyncController)?.reloadPage()
            return
        }
        guard let wv = webView else { openDashboardWindow(); return }
        if wv.url.map(NocapEndpoint.isLocalURL) != true { webDelegate.loadDashboard(in: wv) }
        else { wv.reload() }
    }
    @objc private func newChatFromMenu() { enqueueWebAction(.newChat) }
    // The page answers ⌘K itself while it has the keyboard focus, so the key equivalent only gets here when it does not.
    @objc private func commandPaletteFromMenu() { enqueueWebAction(.commandPalette) }
    // WebKit offers ⌘⇧T to the page first and only forwards it here when the page did not call preventDefault(), so it runs once.
    @objc private func reopenClosedSessionFromMenu() {
        if let e = NSApp.currentEvent, e.type == .keyDown, e.isARepeat { return }
        enqueueWebAction(.reopenClosedSession)
    }
    @objc private func zoomIn() { setPageZoom { $0 * 1.1 } }
    @objc private func zoomOut() { setPageZoom { $0 / 1.1 } }
    @objc private func zoomActualSize() { setPageZoom { _ in 1.0 } }
    @objc private func openSettingsFromMenu() { enqueueWebAction(.settings("general", checkUpdate: false)) }
    @objc private func checkForUpdatesFromMenu() { enqueueWebAction(.settings("general", checkUpdate: true)) }
    private func setPageZoom(_ change: (CGFloat) -> CGFloat) {
        guard let wv = menuWebView else { return }
        let zoom = min(max(change(wv.pageZoom), 0.5), 3.0)
        wv.pageZoom = zoom
        if wv === webView { UserDefaults.standard.set(Double(zoom), forKey: Self.pageZoomKey) }
    }

    private func setupStatusBar() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        statusItem.button?.font = .monospacedDigitSystemFont(ofSize: 12, weight: .semibold)
        statusItem.button?.action = #selector(togglePopover); statusItem.button?.target = self
        updateStatusBar()
        let pop = NSPopover(); pop.behavior = .transient; pop.delegate = self; popover = pop
    }

    private func updateStatusBar() {
        guard let button = statusItem.button else { return }
        let dashboard = store.errorText == nil ? store.dashboard : nil
        let title = store.menuBarMode == "icon" ? "" : dashboard.map { formatMenuBarTitle($0) } ?? "--%"
        let approvals = store.pendingApprovalCount
        let interrupted = store.interruptedCount
        let botsRunning = store.activeBotRunCount
        let needsYou = store.needsYouCount
        let gauge = MenuBarGauge(dashboard: dashboard, hasApprovals: approvals > 0 || needsYou > 0, hasInterrupted: interrupted > 0)
        if gauge.looksDifferent(from: lastGauge) {
            button.image = gauge.image()
            lastGauge = gauge
        }
        if button.title != title { button.title = title }
        let imagePosition: NSControl.ImagePosition = title.isEmpty ? .imageOnly : .imageLeading
        if button.imagePosition != imagePosition { button.imagePosition = imagePosition }
        let channels = dashboard == nil ? t("대시보드 대기 중", "Waiting for dashboard") : gauge.summary
        let summary = statusBarSummary(channels: channels, approvals: approvals, interrupted: interrupted,
                                       botsRunning: botsRunning, needsYou: needsYou)
        if summary != lastStatusSummary {
            lastStatusSummary = summary
            button.toolTip = summary
            button.setAccessibilityLabel(summary)
        }
    }

    @objc private func togglePopover() {
        guard let button = statusItem.button else { return }
        if popover.isShown { popover.performClose(nil); return }
        if popover.contentViewController == nil {
            let controller = NSHostingController(rootView: MenuBarPopoverView(
                store: store,
                onOpenWindow: { [weak self] in self?.popover.performClose(nil); self?.openDashboardWindow() },
                onOpenNotifications: { [weak self] in self?.popover.performClose(nil); self?.enqueueWebAction(.notifications) },
                onOpenSettings: { [weak self] in self?.popover.performClose(nil); self?.enqueueWebAction(.settings("general", checkUpdate: false)) },
                onOpenBrowser: { [weak self] in self?.popover.performClose(nil); NSWorkspace.shared.open(NocapEndpoint.base) },
                onOpenPairing: { [weak self] in self?.popover.performClose(nil); self?.enqueueWebAction(.pairing) },
                onCheckUpdates: { [weak self] in self?.popover.performClose(nil); self?.checkForUpdatesFromMenu() },
                onQuit: { NSApp.terminate(nil) },
                onStopServer: { [weak self] in self?.popover.performClose(nil); self?.stopServerAndQuit() },
                onOpenThread: { [weak self] id in self?.popover.performClose(nil); self?.enqueueWebAction(.openThread(id)) },
                onOpenBots: { [weak self] tab, id in self?.popover.performClose(nil); self?.enqueueWebAction(.bots(tab: tab, id: id)) }
            ))
            controller.sizingOptions = [.preferredContentSize, .intrinsicContentSize]
            popover.contentViewController = controller
            popover.contentSize = controller.view.fittingSize
        }
        store.refresh(forceBackend: false); store.fetchSetupStatus(); store.fetchUpdateStatus(); store.refreshKeepAwakeSignals()
        popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        NSApp.activate(ignoringOtherApps: true); refreshAdaptivePolling()
    }

    func popoverDidShow(_ n: Notification) { refreshNotificationAuthStatus(); refreshAdaptivePolling() }
    func popoverDidClose(_ n: Notification) {
        popover.contentViewController = nil
        refreshAdaptivePolling()
    }

    private func openDashboardWindow() {
        suppressReopenUntil = .distantPast; pendingReopenWorkItem?.cancel(); pendingReopenWorkItem = nil
#if NOCAP_KOASR
        refreshSpeechWarmth(opening: true)
#endif
        if let win = mainWindow {
            win.makeKeyAndOrderFront(nil); NSApp.activate(ignoringOtherApps: true)
            if let wv = webView, wv.url.map(NocapEndpoint.isLocalURL) != true, !wv.isLoading { webDelegate.loadDashboard(in: wv) }
            refreshAdaptivePolling(immediateIfStale: true); return
        }
        let cfg = WKWebViewConfiguration()
        cfg.userContentController.addUserScript(WKUserScript(
            source: "window.__nocapNativeGoogleBilling=true;window.__nocapNativeClaudeBilling=true;window.__nocapNativeApiCreditBalance=true;window.__NOCAP_NATIVE_VOICE__=true;window.__nocapNativePickFolder=true;",
            injectionTime: .atDocumentStart, forMainFrameOnly: true
        ))
        cfg.userContentController.add(webDelegate.voiceMessageHandler, name: "nocapVoice")
        ["nocapSync", "nocapGoogleBilling", "nocapClaudeBilling", "nocapApiCreditBalance"].forEach { cfg.userContentController.add(webDelegate, name: $0) }
        cfg.userContentController.addScriptMessageHandler(webDelegate, contentWorld: .page, name: "nocapPickFolder")
        webDelegate.checkBackend = { [weak self] done in
            guard let self else { done(.down); return }
            self.backendQueue.async { let h = self.probeBackendHealth(); DispatchQueue.main.async { done(h) } }
        }
        webDelegate.onDashboardFinished = { [weak self] in
            self?.runWebHook()
            self?.forwardLiveNotificationsToWebView()
        }
        webDelegate.onViewedSessionsChanged = { [weak self] in
            guard let self else { return }
            self.viewing.record(self.viewedSessions)
        }
        webDelegate.onSyncRequested = { [weak self] in self?.store.refresh(forceBackend: false); self?.store.refreshKeepAwakeSignals(); self?.drainPendingNotifications() }
        webDelegate.onLanguageChanged = { [weak self] in
#if NOCAP_KOASR
            self?.refreshSpeechWarmth()
#endif
            self?.setupMainMenu()
            self?.updateNotificationCategories()
            self?.updateStatusBar()
            self?.store.refreshAfterStudioChange()
        }
        webDelegate.onMenuBarModeSaved = { [weak self] in self?.store.studioSavedMenuBarMode() }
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

    func windowDidBecomeKey(_ n: Notification) { viewing.record(viewedSessions); refreshNotificationAuthStatus() }
    func windowDidResignKey(_ n: Notification) { viewing.record([]) }
    func windowDidMiniaturize(_ n: Notification) { refreshAdaptivePolling() }
    func windowDidDeminiaturize(_ n: Notification) { refreshAdaptivePolling(immediateIfStale: true) }
    func windowDidChangeOcclusionState(_ n: Notification) {
        // Before startPolling runs, an early poll would make it skip its own as "fresh".
        guard store.hasStartedPolling else { refreshAdaptivePolling(); return }
        refreshAdaptivePolling(immediateIfStale: true); drainPendingNotifications()
    }
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        webDelegate.cancelFolderPicker()
        activeSyncs.values.forEach { $0.cancel() }; webDelegate.stopVoice(); sender.orderOut(nil); refreshAdaptivePolling(); return false
    }

    // MARK: Backend Supervision (background queue only)

    private func otherInstances() -> [NSRunningApplication] {
        let myPid = ProcessInfo.processInfo.processIdentifier, bid = Bundle.main.bundleIdentifier ?? "local.nocap.app"
        return NSRunningApplication.runningApplications(withBundleIdentifier: bid).filter { $0.processIdentifier != myPid && !$0.isTerminated }
    }

    static func acceptLaunch<T>(background: Bool, others: [T], terminate: (T) -> Void) -> Bool {
        if background && !others.isEmpty { return false }
        others.forEach(terminate)
        return true
    }

    private func shouldAbortBackendWork() -> Bool { backendStateLock.lock(); defer { backendStateLock.unlock() }; return isTerminating || stoppingServer }

    @objc private func stopServerAndQuit() {
        let alert = NSAlert()
        alert.messageText = t("서버까지 종료할까요?", "Stop the server and quit?")
        alert.informativeText = t("모바일 연결과 예약 작업이 멈춥니다. nocap을 다시 열면 서버가 시작됩니다. 작업이나 업데이트가 진행 중이면 종료하지 않습니다.",
                                  "Mobile access and scheduled jobs will pause until you reopen nocap. Active work and updates prevent shutdown.")
        alert.addButton(withTitle: t("취소", "Cancel"))
        alert.addButton(withTitle: t("서버까지 종료", "Stop Server and Quit"))
        NSApp.activate(ignoringOtherApps: true)
        guard alert.runModal() == .alertSecondButtonReturn else { return }
        backendStateLock.lock()
        guard !stoppingServer && !isTerminating else { backendStateLock.unlock(); return }
        stoppingServer = true
        backendStateLock.unlock()
        backendQueue.async { [weak self] in
            guard let self else { return }
            let reply = self.syncGet(NocapEndpoint.api("health"), timeout: 1)
            let stopped = reply.refused || (reply.status == 200 && reply.data.flatMap(NocapHealth.verified)
                .map { self.stopIdleServerLocked(expected: $0.pid) } == true)
            DispatchQueue.main.async {
                if stopped { NSApp.terminate(nil); return }
                self.backendStateLock.lock(); self.stoppingServer = false; self.backendStateLock.unlock()
                let warning = NSAlert()
                warning.messageText = t("서버를 종료하지 않았습니다.", "The server was left running.")
                warning.informativeText = t("작업이나 업데이트가 끝난 뒤 다시 시도하세요. 이 앱에서 시작한 서버만 종료할 수 있습니다.",
                                             "Try again once work and updates finish. You can only stop a server started by this app.")
                warning.runModal()
            }
        }
    }

    private func syncGet(_ url: URL, timeout: TimeInterval) -> (status: Int, data: Data?, refused: Bool) {
        let lock = NSLock(), sem = DispatchSemaphore(value: 0)
        var status = 0, outData: Data?, refused = false
        let task = NocapEndpoint.session.dataTask(with: URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)) { data, resp, err in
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

    // Confined to backendQueue. Retry a pending bundle handoff even if a long
    // running conversation outlived the first launch of the upgraded UI.
    private var handoffScheduled = false
    private func retryBundleHandoffLocked() {
        guard !handoffScheduled, !shouldAbortBackendWork() else { return }
        handoffScheduled = true
        backendQueue.asyncAfter(deadline: .now() + 30) { [weak self] in
            self?.handoffScheduled = false
            self?.ensureBackendRunningLocked()
        }
    }

    private func probeBackendHealth(timeout: TimeInterval = 0.6) -> BackendHealth {
        let h = syncGet(NocapEndpoint.api("health"), timeout: timeout)
        guard h.status == 200 else { return h.status != 0 ? .portConflict : h.refused ? .down : .stale(pid: nil) }
        guard let data = h.data, let status = NocapHealth.verified(data) else { return .portConflict }
        // A newer GUI can reconnect to a working server after a bundle swap.
        // Never interrupt a turn to adopt the new binary.
        if status.desktop_server == true {
            backendStateLock.lock(); let ownChild = backendProcess?.processIdentifier == status.pid; backendStateLock.unlock()
            let differentVersion = cachedBundleVersion.map { !$0.isEmpty && status.version != $0 } ?? false
            if replacedBundledServer(status.pid) || (!ownChild && differentVersion && ownsBundledServer(status.pid)) {
                retryBundleHandoffLocked()
                if !status.runningWork { return .stale(pid: status.pid) }
            }
        }
        if status.ui_ok == false { return .stale(pid: status.pid) }
        let root = syncGet(NocapEndpoint.base, timeout: timeout)
        guard root.status == 200, (root.data?.count ?? 0) > 50 else { return .stale(pid: status.pid) }
        if let binary = Bundle.main.resourceURL?.appendingPathComponent("nocap-server") {
            status.rememberBundledServer(at: binary)
        }
        return .ready
    }

    private func replacedBundledServer(_ pid: pid_t) -> Bool {
        guard let bin = Bundle.main.resourceURL?.appendingPathComponent("nocap-server"),
              let identity = DesktopServerIdentity(pid: pid, binary: bin) else { return false }
        return identity.hasReplacedBinary(UserDefaults.standard.dictionary(forKey: DesktopServerIdentity.key))
    }

    private func ownsBundledServer(_ pid: pid_t) -> Bool {
        guard pid > 1, let res = Bundle.main.resourceURL else { return false }
        if replacedBundledServer(pid) { return true }
        return DesktopServerIdentity.matchesExecutable(pid: pid, binary: res.appendingPathComponent("nocap-server"))
    }

    private func stopIdleServerLocked(expected pid: pid_t, handoff: Bool = false) -> Bool {
        backendStateLock.lock(); let changing = isUpdateInProgress || isTerminating; backendStateLock.unlock()
        guard !changing else { return false }
        let upd = syncGet(NocapEndpoint.api("update/status"), timeout: 1)
        guard upd.status == 200, let data = upd.data, let update = try? JSONDecoder().decode(TRUpdateStatus.self, from: data) else { return false }
        let h = syncGet(NocapEndpoint.api("health"), timeout: 1)
        guard h.status == 200, let status = h.data.flatMap(NocapHealth.verified),
              status.mayStop(expected: pid, updating: update.updating, owned: ownsBundledServer(pid)),
              kill(pid, handoff ? SIGUSR2 : SIGUSR1) == 0 else { return false }
        // No forced kill. A newer request may have won the race at the server.
        let deadline = Date().addingTimeInterval(7)
        repeat {
            Thread.sleep(forTimeInterval: 0.1)
            if kill(pid, 0) == -1 && errno == ESRCH { return probeBackendHealth() == .down }
        } while Date() < deadline
        return false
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

    static func backendEnvironment(_ inherited: [String: String], axTrusted: Bool) -> [String: String] {
        var env = inherited
        // A standalone CLI override must not send the bundled child to a different port from WebKit.
        env["NOCAP_PORT"] = String(NocapEndpoint.port)
        env.removeValue(forKey: "NOCAP_PARENT_PID")
        env["NOCAP_DESKTOP_SERVER"] = "1"
        env.removeValue(forKey: "NOCAP_PARENT_AX")
        if env["NOCAP_LANG"] == nil { env["NOCAP_LANG"] = t("ko", "en") }
        if axTrusted { env["NOCAP_PARENT_AX"] = "1" }
        return env
    }

    static func desktopServerProcess(_ bin: URL, environment: [String: String]) -> Process {
        let proc = Process()
        proc.executableURL = bin
        proc.currentDirectoryURL = bin.deletingLastPathComponent()
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        proc.environment = environment
        return proc
    }

    private func ensureBackendRunningLocked() {
        guard !shouldAbortBackendWork() else { return }
        var health = probeBackendHealth(timeout: 0.5)
        if case .stale = health { health = confirmBackendStaleLocked() }
        guard !shouldAbortBackendWork() else { return }
        switch health {
        case .ready, .portConflict: return
        case .stale(let pid):
            guard let pid, stopIdleServerLocked(expected: pid, handoff: true), !shouldAbortBackendWork() else { return }
        case .down: break
        }
        guard let resDir = Bundle.main.resourceURL else { return }
        let bin = resDir.appendingPathComponent("nocap-server")
        guard FileManager.default.isExecutableFile(atPath: bin.path) else { return }

        // The Rust server binds the loopback listener before opening any mutable
        // files. If two GUIs launch concurrently only one can start background work.
        backendStateLock.lock(); let alreadyLaunched = backendProcess?.isRunning == true; backendStateLock.unlock()
        guard !alreadyLaunched && !shouldAbortBackendWork() else { return }
        let proc = Self.desktopServerProcess(bin, environment:
            Self.backendEnvironment(ProcessInfo.processInfo.environment, axTrusted: AXIsProcessTrusted()))
        proc.terminationHandler = { [weak self] finished in
            guard let self else { return }
            self.backendStateLock.lock(); if self.backendProcess === finished { self.backendProcess = nil }; self.backendStateLock.unlock()
        }
        do { try proc.run() } catch { return }
        backendStateLock.lock(); backendProcess = proc; backendStateLock.unlock()

        for _ in 0..<30 where !shouldAbortBackendWork() {
            if !proc.isRunning { return }
            if probeBackendHealth(timeout: 0.2) == .ready { return }
            Thread.sleep(forTimeInterval: 0.1)
        }
    }
}

#if NOCAP_SHELL_TESTS || NOCAP_TEST
import JavaScriptCore

private func testLiveDelivery(_ notice: TRPendingNotification, next: TRPendingNotification) {
    let now = Date(timeIntervalSince1970: 1)
    var queue = WebNotificationQueue()
    let js = JSContext()!
    js.evaluateScript("var window = {}; var received = []")
    queue.append([notice], now: now)
    let first = queue.beginDelivery(now: now)
    let missing = AppDelegate.liveNotificationScript(AppDelegate.notificationBatch(first, privacyMode: false).live)!
    precondition(js.evaluateScript(missing)?.toBool() == false)
    precondition(queue.beginDelivery(now: now).isEmpty)
    queue.finishDelivery(handled: false)

    js.evaluateScript("window.__nocapOnLiveNotifications = items => received.push(...items)")
    let retry = queue.beginDelivery(now: now)
    let script = AppDelegate.liveNotificationScript(AppDelegate.notificationBatch(retry, privacyMode: true).live)!
    precondition(!script.contains("Private Project") && !script.contains("secret-link"))
    precondition(js.evaluateScript(script)?.toBool() == true)
    precondition(js.evaluateScript("received.length === 1 && received[0].id === '8' && received[0].session_target.session_id === 'fixture' && received[0].session_target.resume_id === 'native'")?.toBool() == true)
    queue.append([next], now: now)
    queue.finishDelivery(handled: true)
    precondition(queue.beginDelivery(now: now).map(\.id) == [next.id])
    queue.finishDelivery(handled: true)
    precondition(queue.beginDelivery(now: now).isEmpty)

    queue.append([notice], now: now)
    precondition(queue.beginDelivery(now: now.addingTimeInterval(121)).isEmpty)
    queue.append([notice], now: now)
    for _ in 0..<12 {
        precondition(queue.beginDelivery(now: now).count == 1)
        queue.finishDelivery(handled: false)
    }
    precondition(queue.beginDelivery(now: now).isEmpty)
}

private func testMixer() throws {
    let decoder = JSONDecoder()
    let store = RadarStore()
    var updates = 0
    store.onStatusChange = { updates += 1 }
    let threads = try decoder.decode([TRThreadActivity].self, from: Data(#"""
    [
        {"thread_id":"first","provider":"codex","title":"Plan","pending_approval_count":2},
        {"thread_id":"working","active_turn_id":"turn","status":"running"},
        {"thread_id":"second","provider":"claude","title":"Check user@example.org","status":"needs_approval","pending_approval_count":1}
    ]
    """#.utf8))
    store.applyThreadActivity(threads)
    precondition(store.pendingApprovalCount == 3 && store.runningAgentCount == 1 && store.isKeepAwakeNeeded)
    precondition(store.pendingApprovalThreads.map(\.id) == ["first", "second"])
    let second = store.pendingApprovalThreads[1]
    precondition(second.provider == "claude" && second.count == 1)
    precondition(maskedEmails(second.title) == "Check u***@example.org")
    precondition(PendingWebAction.openThread(second.id).script.contains(#"__nocapOpenThread("second")"#))
    store.applyThreadActivity([])
    precondition(store.pendingApprovalCount == 0 && !store.isKeepAwakeNeeded && updates == 2)

    let disconnected = RadarStore()
    var activitySleepChanges: [Bool] = []
    disconnected.onKeepAwakeChange = { activitySleepChanges.append($0) }
    disconnected.applyThreadOutcome(.updated(threads))
    disconnected.applyThreadOutcome(.failed(URLError(.networkConnectionLost)))
    disconnected.applyThreadOutcome(.unchanged)
    precondition(disconnected.pendingApprovalCount == 3 && activitySleepChanges == [true])
    disconnected.applyThreadOutcome(.failed(URLError(.timedOut)))
    precondition(disconnected.pendingApprovalCount == 3 && disconnected.isKeepAwakeNeeded)
    disconnected.applyThreadOutcome(.failed(URLError(.cannotConnectToHost)))
    precondition(disconnected.activityUnavailable && !disconnected.isKeepAwakeNeeded)
    precondition(disconnected.pendingApprovalCount == 0 && disconnected.runningAgentCount == 0)
    disconnected.applyThreadOutcome(.updated(threads))
    precondition(!disconnected.activityUnavailable && disconnected.pendingApprovalCount == 3 && disconnected.isKeepAwakeNeeded)
    precondition(activitySleepChanges == [true, false, true])

    let interruptedBatch = try decoder.decode([TRThreadActivity].self, from: Data(#"""
    [
        {"thread_id":"int-restart","provider":"codex","title":"Deploy dev@example.org","status":"idle","interrupted_reason":"interrupted_by_restart"},
        {"thread_id":"int-closed","provider":"claude","title":"","status":"error","interrupted_reason":"transport_closed"},
        {"thread_id":"int-legacy","provider":"antigravity","title":"Legacy","status":"idle","last_error":"interrupted_by_restart"},
        {"thread_id":"err-normal","provider":"codex","title":"Rate limit","status":"error","last_error":"rate_limit_exceeded"},
        {"thread_id":"resumed","provider":"codex","title":"Running now","status":"running","active_turn_id":"turn-2","interrupted_reason":"interrupted_by_restart"}
    ]
    """#.utf8))
    let interruptedOnly = Array(interruptedBatch.prefix(4))
    store.applyThreadActivity(interruptedOnly)
    precondition(store.interruptedCount == 3 && store.runningAgentCount == 0 && store.pendingApprovalCount == 0)
    precondition(!store.isKeepAwakeNeeded && updates == 3)
    precondition(store.interruptedThreads.map(\.id) == ["int-restart", "int-closed", "int-legacy"])
    precondition(store.interruptedThreads.map(\.reasonLabel) == ["Restart", "Disconnected", "Restart"])
    precondition(store.interruptedThreads[1].title == "Untitled thread")
    precondition(maskedEmails(store.interruptedThreads[0].title) == "Deploy d***@example.org")
    precondition(PendingWebAction.openThread(store.interruptedThreads[0].id).script.contains(#"__nocapOpenThread("int-restart")"#))
    store.applyThreadActivity(interruptedBatch)
    precondition(store.interruptedCount == 3 && store.runningAgentCount == 1 && store.isKeepAwakeNeeded && updates == 3)
    store.applyThreadActivity([])
    precondition(store.interruptedCount == 0 && !store.isKeepAwakeNeeded && updates == 4)

    var botKeepAwakeEvents: [Bool] = []
    store.onKeepAwakeChange = { botKeepAwakeEvents.append($0) }
    let runningBots = try decoder.decode(TRBotsListResponse.self, from: Data(#"""
    {"bots":[],"active_run_count":2,"pending_needs_you_count":0}
    """#.utf8))
    store.applyBotsOutcome(.updated(runningBots))
    precondition(store.activeBotRunCount == 2 && store.hasActiveBotRun && store.needsYouCount == 0)
    precondition(store.isKeepAwakeNeeded && botKeepAwakeEvents == [true] && updates == 5)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false,
                                     isUIVisible: false, isKeepAwakeNeeded: store.isKeepAwakeNeeded,
                                     keepAwakeForBankedRedeem: false).interval == 120)

    let needsYouResp = try decoder.decode(TRNeedsYouListResponse.self, from: Data(#"""
    {"pending_count":2,"items":[
        {"id":"ny-1","bot_id":"b1","bot_name":"Nightly","run_id":"r1","provider":"codex","status":"pending",
         "title":"Merge patch for ops@example.org","summary":"1 file","worktree_path":"/Users/secret/repo"},
        {"id":"ny-2","bot_id":"b2","bot_name":"Audit","run_id":"r2","provider":"claude","status":"pending",
         "title":"","summary":"Review findings"},
        {"id":"ny-done","bot_id":"b1","bot_name":"Nightly","run_id":"r0","provider":"codex","status":"resolved",
         "title":"Already merged","summary":"done"}
    ]}
    """#.utf8))
    store.applyNeedsYouOutcome(.updated(needsYouResp))
    precondition(store.needsYouCount == 2 && store.needsYouItems.map(\.id) == ["ny-1", "ny-2"] && updates == 6)
    precondition(store.needsYouItems[0].displayTitle(privacyMode: false) == "Nightly · Merge patch for o***@example.org")
    precondition(store.needsYouItems[0].displayTitle(privacyMode: true) == "CDX Needs You")
    precondition(store.needsYouItems[1].displayTitle(privacyMode: false) == "Audit")
    precondition(store.needsYouItems[1].displayTitle(privacyMode: true) == "CLD Needs You")
    precondition(!store.needsYouItems[0].displayTitle(privacyMode: false).contains("/Users/secret"))
    // With privacy mode off only emails are hidden: a title that names a file stays readable.
    let fileItem = try decoder.decode(TRNeedsYouItem.self, from: Data(#"{"id":"ny-3","title":"Fix /Users/ops/app/main.rs for ops@example.org"}"#.utf8))
    precondition(fileItem.displayTitle(privacyMode: false) == "Fix /Users/ops/app/main.rs for o***@example.org")

    // Hard safety invariant: once active_run_count drops to 0, pending Needs You items + interrupted threads MUST NOT hold keep-awake.
    let finishedBots = try decoder.decode(TRBotsListResponse.self, from: Data(#"""
    {"bots":[],"active_run_count":0,"pending_needs_you_count":2}
    """#.utf8))
    store.applyBotsOutcome(.updated(finishedBots))
    store.applyThreadActivity(interruptedOnly)
    precondition(store.activeBotRunCount == 0 && !store.hasActiveBotRun && store.needsYouCount == 2 && store.interruptedCount == 3)
    precondition(!store.isKeepAwakeNeeded && botKeepAwakeEvents == [true, false])
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false,
                                     isUIVisible: false, isKeepAwakeNeeded: store.isKeepAwakeNeeded,
                                     keepAwakeForBankedRedeem: false).interval == nil)
    store.applyThreadActivity([])

    // Repeated /api/bots failures also release bot keep-awake cleanly.
    store.applyBotsOutcome(.updated(runningBots))
    precondition(store.isKeepAwakeNeeded && botKeepAwakeEvents == [true, false, true])
    for _ in 0..<4 { store.applyBotsOutcome(.failed(nil)) }
    precondition(store.activeBotRunCount == 0 && !store.isKeepAwakeNeeded && botKeepAwakeEvents == [true, false, true, false])
    for _ in 0..<4 { store.applyNeedsYouOutcome(.failed(nil)) }
    precondition(store.needsYouCount == 0 && store.needsYouItems.isEmpty)

    // TRDashboard optional bot counters also sync keep-awake & release when 0.
    let dashWithBotRun = try decoder.decode(TRDashboard.self, from: Data(#"{"recommendations":[],"accounts":[],"bots_active_runs":1,"bots_pending_needs_you":3}"#.utf8))
    store.applyDashboard(dashWithBotRun)
    precondition(store.activeBotRunCount == 1 && store.needsYouCount == 3 && store.isKeepAwakeNeeded)
    let dashIdleNeedsYou = try decoder.decode(TRDashboard.self, from: Data(#"{"recommendations":[],"accounts":[],"bots_active_runs":0,"bots_pending_needs_you":3}"#.utf8))
    store.applyDashboard(dashIdleNeedsYou)
    precondition(store.activeBotRunCount == 0 && store.needsYouCount == 3 && !store.isKeepAwakeNeeded)
    let dashCleared = try decoder.decode(TRDashboard.self, from: Data(#"{"recommendations":[],"accounts":[],"bots_active_runs":0,"bots_pending_needs_you":0}"#.utf8))
    store.applyDashboard(dashCleared)
    precondition(store.needsYouCount == 0)

    let fixture = #"""
    {"recommendations":[],"accounts":[
        {"id":"g","provider":"antigravity","label":"G","enabled":true,"has_credentials":true,
         "token_estimate":{"tier_label":"Pro","weekly_capacity_tokens":100},"banked_resets":[],
         "windows":[{"label":"5H","remaining_percent":20,"resets_at":"2026-01-01T06:00:00Z"}]},
        {"id":"x","provider":"codex","label":"X","enabled":true,"has_credentials":true,
         "token_estimate":{"tier_label":"Pro","weekly_capacity_tokens":100},"banked_resets":[],
         "windows":[{"label":"7D","remaining_percent":100,"resets_at":"2026-01-01T00:30:00Z"}]},
        {"id":"l","provider":"claude","label":"L","enabled":true,"has_credentials":true,
         "token_estimate":{"tier_label":"Pro","weekly_capacity_tokens":100},"banked_resets":[],
         "windows":[{"label":"5H","remaining_percent":60,"resets_at":"2026-01-01T06:00:01Z"}]}
    ]}
    """#
    let dash = try decoder.decode(TRDashboard.self, from: Data(fixture.utf8))
    precondition(dash.accounts.allSatisfy(\.canSwitch))
    let active = fixture.replacingOccurrences(of: #""has_credentials":true"#, with: #""has_credentials":true,"is_active_local":true"#)
    let activeDash = try decoder.decode(TRDashboard.self, from: Data(active.utf8))
    precondition(!activeDash.accounts.contains(where: \.canSwitch))
    let disabled = fixture.replacingOccurrences(of: #""enabled":true"#, with: #""enabled":false"#)
    let disabledDash = try decoder.decode(TRDashboard.self, from: Data(disabled.utf8))
    precondition(!disabledDash.accounts.contains(where: \.canSwitch))
    precondition([0.0, 0.4, 0.5, 1.0, 1.49, 1.5].map(quotaNumber) == ["0", "<1", "<1", "1", "1", "2"])
    let pools = #"""
    {"recommendations":[],"auto_failover":{"enabled":true,"codex":false,"claude":false,"antigravity":true,"threshold_percent":5},
     "accounts":[{"id":"a","provider":"antigravity","label":"G","enabled":true,"banked_resets":[],
     "token_estimate":{"tier_label":"Pro","weekly_capacity_tokens":1},
     "windows":[{"label":"Gemini Session","remaining_percent":5.49},{"label":"Claude Weekly","remaining_percent":80}]}]}
    """#
    let poolDash = try decoder.decode(TRDashboard.self, from: Data(pools.utf8))
    let poolAccount = poolDash.accounts[0]
    let oldServer = pools.replacingOccurrences(of: #","threshold_percent":5"#, with: "")
    let legacy = try decoder.decode(TRDashboard.self, from: Data(oldServer.utf8))
    precondition(legacy.poolThreshold == 1 && legacy.accounts[0].id == "a")
    let pair = poolAccount.primaryWindows(at: Date(), threshold: poolDash.poolThreshold)
    precondition(pair.session == nil && pair.weekly?.remaining_percent == 80)
    precondition(poolAccount.primaryWindows(at: Date(), threshold: dash.poolThreshold).session?.remaining_percent == 5.49)
    for (raw, threshold) in [("5.5", 5), ("0.4", 0)] {
        let changed = try decoder.decode(TRDashboard.self, from: Data(pools.replacingOccurrences(of: "5.49", with: raw).utf8))
        precondition(changed.accounts[0].primaryWindows(at: Date(), threshold: threshold).session?.label == "Gemini Session")
    }
    let buckets = pools.replacingOccurrences(of: #""Gemini Session""#, with: #""Gemini Flash""#)
        .replacingOccurrences(of: #""Claude Weekly""#, with: #""Gemini Pro""#)
        .replacingOccurrences(of: "5.49", with: "90")
    let models = try decoder.decode(TRDashboard.self, from: Data(buckets.utf8))
    precondition(models.accounts[0].primaryWindows(at: Date(), threshold: 5).session?.label == "Gemini Pro")
    let now = parseISO8601Date("2026-01-01T00:00:00Z")!
    let recommended = #"[{"provider":"claude","account_id":"l","label":"L","tier_label":"Pro","headline":"Next"}]"#
    for (mode, title) in [("icon", ""), ("top", "#1 60%"), ("cook_first", "#1 60%"), ("providers", "C100 L60 A20"), ("overall", "60%")] {
        let json = fixture.replacingOccurrences(of: #""recommendations":[]"#, with: #""menu_bar_mode":"\#(mode)","recommendations":\#(recommended)"#)
        let model = try decoder.decode(TRDashboard.self, from: Data(json.utf8))
        precondition(formatMenuBarTitle(model, now: now) == title)
    }
    let gauge = MenuBarGauge(dashboard: dash, hasApprovals: true, now: now)
    precondition(gauge.levels == [5, 3, 1] && gauge.image().isTemplate && gauge.image().size == NSSize(width: 18, height: 16))
    let interruptedGauge = MenuBarGauge(dashboard: dash, hasApprovals: false, hasInterrupted: true, now: now)
    let bothGauge = MenuBarGauge(dashboard: dash, hasApprovals: true, hasInterrupted: true, now: now)
    precondition(interruptedGauge != gauge && bothGauge != gauge && bothGauge != interruptedGauge)
    precondition(interruptedGauge.image().isTemplate && bothGauge.image().size == NSSize(width: 18, height: 16))
    precondition(statusBarSummary(channels: gauge.summary, approvals: 0, interrupted: 2) == "nocap · \(gauge.summary) · 2 interrupted")
    precondition(statusBarSummary(channels: gauge.summary, approvals: 1, interrupted: 1) == "nocap · \(gauge.summary) · 1 awaiting approval · 1 interrupted")
    precondition(statusBarSummary(channels: gauge.summary, approvals: 0, interrupted: 0, botsRunning: 1, needsYou: 2)
        == "nocap · \(gauge.summary) · 1 bot running · 2 needs you")
    let needsYouGauge = MenuBarGauge(dashboard: dash, hasApprovals: 0 > 0 || 2 > 0, hasInterrupted: false, now: now)
    precondition(needsYouGauge == gauge && needsYouGauge.hasApprovals)
    precondition(Recovery.upcoming(disabledDash.accounts, now: now).isEmpty)
    precondition(Recovery.upcoming(dash.accounts, now: now).map(\.label) == ["7D 30m", "5H 6h0m"])

    // View-only quota-reset expiry gauge drop (#69550): depleted 0% window drops alarm state once resets_at <= now.
    let resetExpiryFixture = #"""
    {"menu_bar_mode":"providers","recommendations":[{"provider":"claude","account_id":"l","label":"L","tier_label":"Pro","headline":"Next","weekly_remaining":0}],
     "accounts":[{"id":"l","provider":"claude","label":"L","enabled":true,"has_credentials":true,
      "token_estimate":{"tier_label":"Pro","weekly_capacity_tokens":100,"remaining_weekly_tokens":0},"banked_resets":[],
      "windows":[{"id":"seven_day","label":"7D","remaining_percent":0,"resets_at":"2026-01-01T06:00:00Z"}]}]}
    """#
    let resetDash = try decoder.decode(TRDashboard.self, from: Data(resetExpiryFixture.utf8))
    let accountStore = RadarStore()
    let unavailable = #"{"accounts":[],"recommendations":[],"account_store_unavailable":true}"#
    accountStore.applyDashboard(try decoder.decode(TRDashboard.self, from: Data(unavailable.utf8)))
    precondition(accountStore.dashboard == nil && accountStore.errorText == "Could not read the saved accounts.")
    accountStore.applyDashboard(resetDash)
    precondition(accountStore.dashboard?.accounts.count == 1 && accountStore.errorText == nil)
    let beforeExpiry = parseISO8601Date("2026-01-01T05:59:59Z")!
    let atExpiry = parseISO8601Date("2026-01-01T06:00:00Z")!
    precondition(!resetDash.accounts[0].windows[0].isResetElapsed(at: beforeExpiry))
    precondition(resetDash.accounts[0].windows[0].effectiveRemainingPercent(at: beforeExpiry) == 0)
    precondition(formatMenuBarTitle(resetDash, now: beforeExpiry) == "L0")
    precondition(computeOverallRemainingPercent(resetDash, now: beforeExpiry) == 0)
    precondition(MenuBarGauge(dashboard: resetDash, hasApprovals: false, now: beforeExpiry).levels == [0, 0, 0])
    precondition(resetDash.accounts[0].windows[0].isResetElapsed(at: atExpiry))
    precondition(resetDash.accounts[0].windows[0].effectiveRemainingPercent(at: atExpiry) == 100)
    precondition(formatMenuBarTitle(resetDash, now: atExpiry) == "L100")
    precondition(computeOverallRemainingPercent(resetDash, now: atExpiry) == 100)
    precondition(MenuBarGauge(dashboard: resetDash, hasApprovals: false, now: atExpiry).levels == [0, 5, 0])
    for channel in MixerChannel.allCases {
        let target = channel.accounts(in: dash)[0]
        let url = NocapEndpoint.api("accounts/\(target.id)/\(channel.activationRoute)")
        precondition(url.path == "/api/accounts/\(target.id)/activate-\(channel.rawValue)")
        func reply(_ status: Int, _ body: String) {
            let http = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: nil)
            store.finishActivation(accountId: target.id, requested: url, data: Data(body.utf8), http: http, error: nil)
        }
        reply(400, #"{"error":"Unavailable"}"#)
        guard case .failed(_, "Unavailable") = store.accountSwitch else { preconditionFailure() }
        reply(500, #"{"ok":true}"#)
        guard case .failed = store.accountSwitch else { preconditionFailure() }
        reply(200, #"{"ok":false,"error":"Rejected"}"#)
        guard case .failed(_, "Rejected") = store.accountSwitch else { preconditionFailure() }
        reply(200, "invalid")
        guard case .failed = store.accountSwitch else { preconditionFailure() }
        reply(200, #"{"ok":true,"daemon_note":"Restart","dashboard":\#(fixture)}"#)
        guard case .succeeded(let id, "Restart") = store.accountSwitch else { preconditionFailure() }
        precondition(id == target.id && store.dashboard?.accounts.count == 3)
    }
}

private func testLoginAndBilling() {
    var stopped: [Int] = []
    func launch(_ background: Bool, _ others: [Int]) -> Bool {
        AppDelegate.acceptLaunch(background: background, others: others) { stopped.append($0) }
    }
    precondition(launch(true, []) && !launch(true, [1]) && stopped.isEmpty)
    precondition(launch(false, [1, 2]) && stopped == [1, 2])
    for mode in ["overall", "providers", "cook_first", "urgent_reset"] {
        precondition(WebNavigationDelegate.isStudioMenuBarMode(mode))
    }
    for invalid: Any? in [nil, 1, "icon", "top", "unknown", ["overall"]] {
        precondition(!WebNavigationDelegate.isStudioMenuBarMode(invalid))
    }

    for interactive in [true, false] {
        let sync = BillingSyncController(kind: .apiCredit(provider: "codex"), accountId: "a", email: nil, interactive: interactive)
        var finished = false
        sync.onFinished = { _ in finished = true }
        for _ in 0..<(interactive ? 12 : 8) { sync.handleNotFound(["status": "not_found"], limit: 8, message: "") }
        precondition(finished == !interactive)
        let named = BillingSyncController(kind: .claude(expectedOrgUuid: nil), accountId: "a", email: "dev@example.org", interactive: interactive)
        let privacy = UserDefaults.standard.object(forKey: "nocap-privacy")
        for hidden in [true, false] {
            UserDefaults.standard.set(hidden, forKey: "nocap-privacy")
            precondition(named.initialBanner.contains(hidden ? "d***@example.org" : "dev@example.org"))
        }
        UserDefaults.standard.set(privacy, forKey: "nocap-privacy")
        let billing = BillingSyncController(kind: .google, accountId: "a", email: nil, interactive: interactive)
        for payload in [billing.webPayload(nil), billing.webPayload(["status": "matched", "interactive": !interactive])] {
            precondition(payload["account_id"] as? String == "a" && payload["interactive"] as? Bool == interactive)
        }
    }
}

private func testUpdateResponses() {
    let store = RadarStore()
    var changes: [Bool] = []
    store.onUpdatingChange = { changes.append($0) }
    func reply(_ status: Int, _ body: String, apply: Bool = false) {
        store.receiveUpdate(apply: apply, data: Data(body.utf8), status: status, error: nil)
    }
    let running = #"{"update_available":true,"updating":true,"latest_version":"2"}"#
    let idle = #"{"update_available":true,"updating":false}"#
    let checkFailed = #"{"update_available":false,"updating":false,"last_error":"Offline"}"#
    reply(200, #"{"update_available":true,"updating":false,"install_mode":"app_bundle","update_kind":"commit","latest_version":"1.9.34","latest_commit":"abcdef1"}"#)
    precondition(!store.updateAvailable && store.updateVersionLabel == nil)
    reply(200, #"{"update_available":true,"updating":false,"install_mode":"app_bundle","update_kind":"release","latest_version":"1.9.35"}"#)
    precondition(store.updateAvailable && store.updateVersionLabel == "v1.9.35")
    reply(200, #"{"update_available":true,"updating":false,"update_kind":"commit","latest_version":"1.9.32","latest_commit":"abcdef1"}"#)
    precondition(store.updateVersionLabel == "abcdef1")
    reply(200, checkFailed)
    precondition(store.updateError == nil)
    reply(202, "", apply: true)
    reply(409, #"{"error":"Busy"}"#, apply: true)
    precondition(!store.isUpdating && store.updateError == "Busy" && changes == [true, false])
    reply(200, idle)
    precondition(store.updateError == nil)
    reply(200, running, apply: true)
    reply(503, "")
    reply(200, running)
    precondition(store.isUpdating && store.updateError == nil && store.updateVersionLabel == "v2")
    reply(200, #"{"update_available":true,"updating":false,"last_error":"Download failed"}"#)
    precondition(store.updateAvailable && store.updateError == "Download failed" && changes == [true, false, true, false])
    reply(200, checkFailed)
    precondition(store.updateError == "Download failed")
    reply(200, idle)
    precondition(store.updateError == nil)
    reply(200, running, apply: true)
    reply(200, #"{"update_available":false,"updating":false,"progress":"Restarting"}"#)
    precondition(store.updateReady && !store.isUpdating && !store.updateAvailable && store.updateError == nil)
}

private func testNativeShell() throws {
    let originalLanguage = UserDefaults.standard.object(forKey: "nocap-lang")
    defer { UserDefaults.standard.set(originalLanguage, forKey: "nocap-lang") }
    setStudioLanguage("ko")
    precondition(remoteStatusSummary(nil) == "확인 중…")
    precondition(statusBarSummary(channels: "CDX", approvals: 2) == "nocap · CDX · 승인 대기 2건")
    precondition(!setStudioLanguage("fr") && !setStudioLanguage("ko") && prefersKorean)
    precondition(setStudioLanguage("en") && remoteStatusSummary(nil) == "Checking…")
    let setup = RadarStore()
    precondition(setup.beginSetupRequest() && !setup.beginSetupRequest())
    setup.finishSetupRequest(true)
    precondition(setup.launchAtLogin && setup.beginSetupRequest() && !setup.beginSetupRequest())
    let loginResponse = HTTPURLResponse(url: NocapEndpoint.api("setup/autostart"), statusCode: 200, httpVersion: nil, headerFields: nil)
    setup.finishLoginChange(data: Data("{}".utf8), http: loginResponse, error: nil)
    precondition(setup.launchAtLogin && !setup.setupBusy)
    precondition(setup.beginSetupRequest())
    setup.finishLoginChange(data: Data(#"{"ok":true,"launch_at_login":false}"#.utf8), http: loginResponse, error: nil)
    precondition(!setup.launchAtLogin && !setup.setupBusy)
    let env = AppDelegate.backendEnvironment(["NOCAP_PORT": "5555", "NOCAP_PARENT_PID": "42", "PATH": "fixture"], axTrusted: true)
    precondition(env["NOCAP_PORT"] == NocapEndpoint.base.port.map(String.init))
    precondition(env["NOCAP_PARENT_PID"] == nil && env["NOCAP_DESKTOP_SERVER"] == "1")
    precondition(env["NOCAP_PARENT_AX"] == "1" && env["PATH"] == "fixture")
    precondition(AppDelegate.backendEnvironment(env, axTrusted: false)["NOCAP_PARENT_AX"] == nil)
    var folderResults: [String] = []
    let cancelled = FolderPickerReply { result, _ in
        let value = result as? [String: Any]
        precondition(value?["cancelled"] as? Bool == true)
        folderResults.append("cancelled")
    }
    cancelled.finish(nil)
    let replacement = FolderPickerReply { result, _ in
        folderResults.append((result as? [String: Any])?["picked"] as? String ?? "")
    }
    cancelled.finish(URL(fileURLWithPath: "/tmp/stale"))
    replacement.finish(URL(fileURLWithPath: "/tmp/new"))
    replacement.finish(nil)
    precondition(folderResults == ["cancelled", "/tmp/new"])
    try testMixer()
    testLoginAndBilling()
    testUpdateResponses()
    let valid = #"{"app":"nocap","ok":true,"pid":42}"#
    precondition(NocapHealth.verified(Data(valid.utf8))?.pid == 42)
    for bad in ["<html></html>", "[]", #"{"ok":true}"#, valid.replacingOccurrences(of: "nocap", with: "other"),
                valid.replacingOccurrences(of: "true", with: "1"), valid.replacingOccurrences(of: "true", with: "false"),
                valid.replacingOccurrences(of: "42", with: "true"), valid.replacingOccurrences(of: "42", with: #""42""#),
                valid.replacingOccurrences(of: "42", with: "0")] {
        precondition(NocapHealth.verified(Data(bad.utf8)) == nil)
    }
    let desktop = #"{"app":"nocap","ok":true,"pid":42,"version":"1.2","desktop_server":true,"active_work":false}"#
    let idleServer = NocapHealth.verified(Data(desktop.utf8))!
    let identity = DesktopServerIdentity(pid: getpid(), binary: URL(fileURLWithPath: "/bin/sh"))!
    precondition(!identity.hasReplacedBinary(identity.record))
    precondition(!identity.hasReplacedBinary(["process": "old-pid", "file": "old-file"]))
    precondition(identity.hasReplacedBinary(["process": identity.process, "file": "old-file"]))
    precondition(idleServer.mayStop(expected: 42, updating: false, owned: true))
    precondition(!idleServer.mayStop(expected: 43, updating: false, owned: true))
    precondition(!idleServer.mayStop(expected: 42, updating: nil, owned: true))
    precondition(!idleServer.mayStop(expected: 42, updating: true, owned: true))
    precondition(!idleServer.mayStop(expected: 42, updating: false, owned: false))
    for unsafe in [valid, desktop.replacingOccurrences(of: "false", with: "true"),
                   desktop.replacingOccurrences(of: "desktop_server", with: "other"),
                   desktop.replacingOccurrences(of: "active_work", with: "other")] {
        precondition(!NocapHealth.verified(Data(unsafe.utf8))!.mayStop(expected: 42, updating: false, owned: true))
    }
    let label = "Account alice+test@example.org"
    precondition(nativeDisplayText(label, maskEmails: true) == "Account a***@example.org" && nativeDisplayText(label, maskEmails: false) == label)

    var activity = PollSequence(), remote = PollSequence()
    let idle = activity.next(), remoteID = remote.next(), active = activity.next()
    precondition(idle != activity.current && active == activity.current && remoteID == remote.current)

    let turnStore = RadarStore()
    var asleepCadence: [RadarStore.PollCadence] = []
    turnStore.onKeepAwakeChange = { keep in
        asleepCadence.append(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false,
                                                 isUIVisible: false, isKeepAwakeNeeded: keep, keepAwakeForBankedRedeem: false))
    }
    turnStore.applyThreadActivity([])
    turnStore.applyThreadActivity(try JSONDecoder().decode([TRThreadActivity].self, from: Data(#"[{"thread_id":"a","status":"running"}]"#.utf8)))
    turnStore.applyThreadActivity([])
    precondition(asleepCadence == [.paused, .idleKeepAwake, .paused])

    func remoteFixture(_ json: String) throws -> TRRemoteStatus {
        try JSONDecoder().decode(TRRemoteStatus.self, from: Data(json.utf8))
    }
    let recycling = try remoteFixture(#"""
    {"enabled":false,"listening":false,"desired_enabled":true,"tunnel_mode":"cloudflare",
     "alternate_endpoints":["http://100.64.0.7:4748"],"tailscale_ip":"100.64.0.7","cloudflared_installed":true}
    """#)
    precondition(recycling.alternate_endpoints == ["http://100.64.0.7:4748"])
    precondition(recycling.desired_enabled == true && !recycling.enabled)
    precondition(recycling.preferredRoute?.tunnel == "cloudflare" && recycling.preferredRoute?.bindAddress == "127.0.0.1")
    let legacy = try remoteFixture(#"{"enabled":true,"listening":true,"tailscale_dns":"mac.example.test","cloudflared_installed":true}"#)
    precondition(legacy.desired_enabled == nil && legacy.alternate_endpoints == nil)
    precondition(legacy.preferredRoute?.tunnel == "tailscale_serve" && legacy.preferredRoute?.bindAddress == "127.0.0.1")
    let direct = try remoteFixture(#"{"enabled":false,"listening":false,"desired_enabled":false,"tailscale_ip":"100.64.0.7","cloudflared_installed":false}"#)
    precondition(direct.preferredRoute?.tunnel == "none" && direct.preferredRoute?.bindAddress == "100.64.0.7")
    let tsHttpsOn = try remoteFixture(#"{"enabled":false,"listening":false,"tailscale_dns":"mac.example.test","tailscale_https_enabled":true,"cloudflared_installed":true}"#)
    precondition(tsHttpsOn.preferredRoute?.tunnel == "tailscale_serve" && tsHttpsOn.preferredRoute?.bindAddress == "127.0.0.1")
    let tsHttpsOffCF = try remoteFixture(#"{"enabled":false,"listening":false,"tailscale_dns":"mac.example.test","tailscale_https_enabled":false,"cloudflared_installed":true}"#)
    precondition(tsHttpsOffCF.preferredRoute?.tunnel == "cloudflare" && tsHttpsOffCF.preferredRoute?.bindAddress == "127.0.0.1")
    let tsHttpsOffIP = try remoteFixture(#"{"enabled":false,"listening":false,"tailscale_dns":"mac.example.test","tailscale_https_enabled":false,"cloudflared_installed":false,"tailscale_ip":"100.64.0.7"}"#)
    precondition(tsHttpsOffIP.preferredRoute?.tunnel == "none" && tsHttpsOffIP.preferredRoute?.bindAddress == "100.64.0.7")

    let remoteStore = RadarStore()
    var keepAwakeChanges: [Bool] = []
    remoteStore.onKeepAwakeChange = { keepAwakeChanges.append($0) }
    remoteStore.applyRemoteStatus(.updated(legacy))
    precondition(remoteStore.isKeepAwakeNeeded)
    remoteStore.applyRemoteStatus(.updated(recycling))
    precondition(remoteStore.isKeepAwakeNeeded && remoteStatusSummary(remoteStore.remote) == "Reconnecting…")
    for _ in 0..<4 { remoteStore.applyRemoteStatus(.failed(nil)) }
    precondition(remoteStore.remote == nil && remoteStore.isKeepAwakeNeeded && keepAwakeChanges == [true])
    remoteStore.applyRemoteStatus(.updated(direct))
    precondition(!remoteStore.isKeepAwakeNeeded && keepAwakeChanges == [true, false])
    for _ in 0..<4 { remoteStore.applyRemoteStatus(.failed(nil)) }
    precondition(remoteStore.remote == nil && !remoteStore.isKeepAwakeNeeded)

    // Daemon-down / connection-refused errors release bot keep-awake immediately on the first failure
    // instead of holding idleSystemSleepDisabled across failureLimit × 120s.
    let botShutdownStore = RadarStore()
    var botShutdownKeepAwake: [Bool] = []
    var botShutdownStatusChanges = 0
    botShutdownStore.onKeepAwakeChange = { botShutdownKeepAwake.append($0) }
    botShutdownStore.onStatusChange = { botShutdownStatusChanges += 1 }
    let activeBotsPayload = try JSONDecoder().decode(
        TRBotsListResponse.self,
        from: Data(#"{"bots":[],"active_run_count":2,"pending_needs_you_count":0}"#.utf8)
    )
    botShutdownStore.applyBotsOutcome(.updated(activeBotsPayload))
    precondition(botShutdownStore.activeBotRunCount == 2 && botShutdownStore.isKeepAwakeNeeded)
    precondition(botShutdownKeepAwake == [true] && botShutdownStatusChanges == 1)
    // A single transient timeout while the daemon is busy does NOT drop keep-awake immediately.
    botShutdownStore.applyBotsOutcome(.failed(URLError(.timedOut)))
    precondition(botShutdownStore.activeBotRunCount == 2 && botShutdownStore.isKeepAwakeNeeded)
    // Connection-refused (cannotConnectToHost) clears activeBotRunCount = 0 immediately on 1st failure.
    botShutdownStore.applyBotsOutcome(.failed(URLError(.cannotConnectToHost)))
    precondition(botShutdownStore.activeBotRunCount == 0 && !botShutdownStore.hasActiveBotRun && !botShutdownStore.isKeepAwakeNeeded)
    precondition(botShutdownKeepAwake == [true, false] && botShutdownStatusChanges == 2)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false,
                                     isUIVisible: false, isKeepAwakeNeeded: botShutdownStore.isKeepAwakeNeeded,
                                     keepAwakeForBankedRedeem: false).interval == nil)
    // networkConnectionLost also releases bot keep-awake immediately on 1st failure.
    botShutdownStore.applyBotsOutcome(.updated(activeBotsPayload))
    precondition(botShutdownStore.activeBotRunCount == 2 && botShutdownStore.isKeepAwakeNeeded)
    botShutdownStore.applyBotsOutcome(.failed(URLError(.networkConnectionLost)))
    precondition(botShutdownStore.activeBotRunCount == 0 && !botShutdownStore.isKeepAwakeNeeded)
    precondition(botShutdownKeepAwake == [true, false, true, false] && botShutdownStatusChanges == 4)
    // POSIX ECONNREFUSED (direct or wrapped) also releases bot keep-awake immediately.
    let dashBotActive = try JSONDecoder().decode(
        TRDashboard.self,
        from: Data(#"{"recommendations":[],"accounts":[],"bots_active_runs":1,"bots_pending_needs_you":0}"#.utf8)
    )
    botShutdownStore.applyDashboard(dashBotActive)
    precondition(botShutdownStore.activeBotRunCount == 1 && botShutdownStore.isKeepAwakeNeeded)
    let posixRefused = NSError(domain: NSPOSIXErrorDomain, code: Int(ECONNREFUSED))
    precondition(isDaemonDownConnectionError(posixRefused) && !isDaemonDownConnectionError(URLError(.cancelled)))
    botShutdownStore.applyBotsOutcome(.failed(posixRefused))
    precondition(botShutdownStore.activeBotRunCount == 0 && !botShutdownStore.isKeepAwakeNeeded)
    precondition(botShutdownKeepAwake == [true, false, true, false, true, false])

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
        precondition(actions.beginDelivery() == nil)
        precondition(!actions.finishDelivery(handled: false))
        actions.retryReady()
    }
    guard case .openThread("fixture")? = actions.beginDelivery() else { preconditionFailure() }
    precondition(actions.finishDelivery(handled: true))
    guard case .newChat? = actions.beginDelivery() else { preconditionFailure() }
    precondition(actions.finishDelivery(handled: true))
    precondition(actions.beginDelivery() == nil)
    actions.append(.reopenClosedSession)
    for attempt in 0..<40 {
        precondition(actions.beginDelivery() == .reopenClosedSession)
        precondition(!actions.finishDelivery(handled: false))
        if attempt == 15 { actions.append(.notifications) }
        precondition(actions.beginDelivery() == nil)
        actions.retryReady()
    }
    precondition(actions.beginDelivery() == .reopenClosedSession)
    precondition(actions.finishDelivery(handled: false))
    precondition(actions.beginDelivery() == .notifications)
    precondition(!actions.finishDelivery(handled: false))
    precondition(AppDelegate.switchAccountID(fromAction: "switch_account:claude:claude-bak") == "claude-bak")
    precondition(AppDelegate.switchAccountID(fromAction: "switch_account:codex:acc-1") == "acc-1")
    precondition(AppDelegate.switchAccountID(fromAction: "switch_account:") == nil)
    precondition(AppDelegate.switchAccountID(fromAction: "open_dashboard") == nil)
    precondition(PendingWebAction.switchAccount("claude-bak").script.contains("__nocapSwitchAccount"))
    precondition(PendingWebAction.commandPalette.script == "typeof window.__nocapOpenCommandPalette === 'function' ? (window.__nocapOpenCommandPalette(), true) : false")
    let reopenScript = PendingWebAction.reopenClosedSession.script
    precondition(reopenScript.contains("nocap:reopen-closed-session") && reopenScript.contains("__nocapOpenView('sessions')"))
    let botsFleetScript = PendingWebAction.bots(tab: "bots", id: nil).script
    precondition(botsFleetScript.contains(#"window.__nocapOpenBots("bots", undefined)"#) && botsFleetScript.contains("window.__nocapOpenView('bots')"))
    let botsNeedsYouScript = PendingWebAction.bots(tab: "needs_you", id: "ny-42").script
    precondition(botsNeedsYouScript.contains(#"window.__nocapOpenBots("needs_you", "ny-42")"#) && botsNeedsYouScript.contains("window.__nocapOpenView('bots')"))
    precondition(AppDelegate.botWebAction(fromAction: "open_bots") == .bots(tab: "bots", id: nil))
    precondition(AppDelegate.botWebAction(fromAction: "bot_needs_you:ny-42") == .bots(tab: "needs_you", id: "ny-42"))
    precondition(AppDelegate.botWebAction(fromAction: "bot_needs_you:bot-1:ny-42") == .bots(tab: "needs_you", id: "ny-42"))
    precondition(AppDelegate.botWebAction(fromAction: "bot_needs_you:") == .bots(tab: "needs_you", id: nil))
    precondition(AppDelegate.botWebAction(fromAction: "bot_needs_you:bad'id") == .bots(tab: "needs_you", id: nil))
    precondition(AppDelegate.botWebAction(fromAction: "bot_run_done:bot-7") == .bots(tab: "bots", id: "bot-7"))
    precondition(AppDelegate.botWebAction(fromAction: "bot_run_done:bot-7:run-9") == .bots(tab: "bots", id: "bot-7"))
    precondition(AppDelegate.botWebAction(fromAction: "open_sessions") == nil)

    let botNotices = try JSONDecoder().decode([TRPendingNotification].self, from: Data(#"""
    [
        {"id":"b1","title":"Needs You · dev@example.org","body":"Worktree ready","action":"bot_needs_you:ny-42"},
        {"id":"b2","title":"리셋권 Bot Done","body":"0 issues","action":"bot_run_done:bot-7"},
        {"id":"b3","title":"Bots Fleet","body":"","action":"open_bots"}
    ]
    """#.utf8))
    let botBatch = AppDelegate.notificationBatch(botNotices, privacyMode: true)
    precondition(botBatch.requests.map(\.content.threadIdentifier) == ["nocap.bots", "nocap.bots", "nocap.bots"])
    precondition(botBatch.requests.allSatisfy { $0.content.categoryIdentifier == "NOCAP_BOTS" })
    precondition(botBatch.requests[0].content.title == "Needs You" && !botBatch.live[0].body.contains("Worktree"))
    precondition(AppDelegate.notificationBatch(botNotices, privacyMode: false).requests[0].content.title == "Needs You · dev@example.org")

    // Privacy mode hides what the popover hides: opening prompts, commands, projects, account names and home folders.
    let privateNotices = try JSONDecoder().decode([TRPendingNotification].self, from: Data(#"""
    [
        {"id":"p1","title":"✅ Claude 응답 완료","body":"Draft the Orion announcement","action":"open_thread:a"},
        {"id":"p2","title":"✅ Claude Code 작업 완료 · orion","body":"\"Orion\" 응답 완료","action":"open_session_chat","session_target":{"provider":"claude","session_id":"s"}},
        {"id":"p3","title":"⚡ Codex 0% 한도 소진 · 수동 전환 가능","body":"Client Atlas 한도 소진 — 예비 계정 Atlas로 전환할까요?","action":"switch_account:codex:b"},
        {"id":"p4","title":"Codex · Client Atlas","body":"Codex Atlases","action":"open_dashboard"},
        {"id":"p5","title":"Codex · orion.Atlas@example.org","body":"","action":"open_dashboard"}
    ]
    """#.utf8))
    let approvals = try JSONDecoder().decode([TRPendingNotification].self, from: Data(#"""
    [
        {"id":"waiting","title":"🔐 Claude Code 승인 필요","body":"Review","action":"open_thread:a"},
        {"id":"other","title":"✅ Claude Code 응답 완료","body":"Other","action":"open_thread:b"}
    ]
    """#.utf8))
    let mixedNotices = Array(privateNotices.prefix(2)) + approvals
    var viewing = ViewedSessionHistory()
    viewing.record(["live:a", "claude:s"], at: 10)
    let foregroundBatch = AppDelegate.notificationBatch(mixedNotices.filter(viewing.shouldDeliver), privacyMode: true)
    precondition(foregroundBatch.requests.map(\.identifier) == ["waiting", "other"])
    precondition(foregroundBatch.live.map(\.id) == ["waiting", "other"])
    precondition(AppDelegate.notificationBatch(mixedNotices, privacyMode: false).requests.count == 4)
    viewing.record(["codex:s"], at: 12)
    precondition(mixedNotices.filter(viewing.shouldDeliver).count == 4)
    viewing.record(["live:a"], at: 20)
    viewing.record([], at: 30)
    viewing.record(["live:a"], at: 40)
    let delayed = try JSONDecoder().decode([TRPendingNotification].self, from: Data(#"""
    [
        {"id":"reminder","created_at_ms":25,"title":"세션 리마인더","body":"Test","action":"open_thread:a"},
        {"id":"before","created_at_ms":25,"title":"✅ Claude Code 응답 완료","body":"Test","action":"open_thread:a"},
        {"id":"away","created_at_ms":35,"title":"✅ Claude Code 응답 완료","body":"Test","action":"open_thread:a"},
        {"id":"back","created_at_ms":45,"title":"✅ Claude Code 응답 완료","body":"Test","action":"open_thread:a"}
    ]
    """#.utf8))
    let delayedBatch = AppDelegate.notificationBatch(delayed.filter(viewing.shouldDeliver), privacyMode: true)
    precondition(delayedBatch.requests.map(\.identifier) == ["away"])
    precondition(delayedBatch.requests[0].content.userInfo["completionKeys"] == nil)
    precondition(delayedBatch.live.first?.created_at_ms == "35")
    viewing.record([], at: 50)
    precondition(delayed.filter(viewing.shouldDeliver).map(\.id) == ["away"])
    let atlas = try ["Atlas", "Client Atlas", "Codex"].map { label in
        try JSONDecoder().decode(TRAccount.self, from: Data(#"{"id":"\#(label)","provider":"codex","label":"\#(label)","enabled":true,"token_estimate":{"tier_label":"Pro","weekly_capacity_tokens":1},"windows":[],"banked_resets":[]}"#.utf8))
    }
    let shown = AppDelegate.notificationBatch(privateNotices, privacyMode: true, accounts: atlas).requests.map(\.content)
    precondition(shown.map(\.title) == ["✅ Claude 응답 완료", "✅ Claude Code 작업 완료", "Suggested account switch", "Codex · C Account", "Codex · o***@example.org"])
    precondition(!shown.contains { ($0.title + $0.body).localizedCaseInsensitiveContains("orion") } && !shown[0].body.isEmpty)
    precondition(shown[2].body == "Click to open." && shown[3].body == "Codex Atlases")
    let switches = try JSONDecoder().decode([TRPendingNotification].self, from: Data(#"""
    [
        {"id":"s","title":"Claude · Suggested account switch","body":"pro@one.test (0%) → pro@two.test (88%)","action":"switch_account:claude:c"},
        {"id":"a","title":"OpenAI Codex · Automatic account switching · 0% · Account switched","body":"pro-02 (0%) → pro (88%)","action":"open_account_switching"},
        {"id":"l","title":"⚡ Codex 0% 자동 페일오버 완료","body":"Deleted","action":"open_dashboard"}
    ]
    """#.utf8))
    let current = TRPendingNotification.currentNotices([privateNotices[2]] + switches)
    precondition(switches[1].switchProvider == "codex")
    precondition(current.map(\.id) == ["s", "a", "l"] && current.allSatisfy { $0.threadIdentifier == "nocap.system" })
    let hidden = AppDelegate.notificationBatch(current, privacyMode: true, accounts: []).live
    precondition(hidden[0].body == "Click to open." && hidden[1].title == switches[1].title && hidden[1].body == "\nClick to open.")
    precondition(hidden[2].action == "open_account_switching" && hidden[2].title == "Automatic account switching")
    for note in ["Restart the Codex app and open terminals to use the new account.", "Codex가 백그라운드에서 다시 시작하고 있어요."] {
        let body = switches[1].body + "\n" + note
        let notice = TRPendingNotification(id: "private", title: switches[1].title, body: body,
                                           action: "open_account_switching", created_at_ms: nil, session_target: nil, reset: nil)
        let batch = AppDelegate.notificationBatch([notice], privacyMode: true)
        precondition(batch.requests[0].content.body == note && batch.live[0].body == "\n" + note)
        precondition(AppDelegate.notificationBatch([notice], privacyMode: false).live[0].body == body)
    }
    precondition(PendingWebAction.settings("autoFailover", checkUpdate: false).script.contains("autoFailover"))
    let early = AppDelegate.notificationBatch(privateNotices, privacyMode: true)
    precondition(!early.requests.contains { ($0.content.title + $0.content.body).contains("Atlas") })
    precondition(!early.live.contains { ($0.title + $0.body).contains("Atlas") })
    precondition(early.requests[2].content.categoryIdentifier == "NOCAP_FAILOVER")
    for label in ["Atlas @ Work", "Atlas (alice@example.org)"] {
        precondition(maskedAccountText([(label, "codex")], "Reset · \(label)") == "Reset · C Account")
    }
    let visible = AppDelegate.notificationBatch(privateNotices, privacyMode: false, accounts: atlas).live
    for (item, notice) in zip(visible, privateNotices) where notice.id != "p3" { precondition(item.body == notice.body) }
    precondition(visible[2].body == "Click to open.")
    precondition(nativeDisplayText("Update target is not writable: /Users/alex/Private Project/nocap.app", maskEmails: true) == "Update target is not writable: ~/•••")

    let resetBatch = try JSONDecoder().decode([TRPendingNotification].self, from: Data(#"""
    [
        {"id":"1","title":"Reminder","body":"A — Reset","action":"open_dashboard","reset":{"id":"first","outcome":false}},
        {"id":"2","title":"Reminder","body":"A — Reset","action":"open_dashboard","reset":{"id":"other","outcome":false}},
        {"id":"3","title":"완료","body":"새 이름","action":"open_dashboard","reset":{"id":"first","outcome":true}},
        {"id":"4","title":"Reminder","body":"A — Reset","action":"open_dashboard"}
    ]
    """#.utf8))
    precondition(resetBatch.map { resetBatch[2].supersedesResetReminder($0) } == [true, false, false, false])
    precondition(!resetBatch[0].supersedesResetReminder(resetBatch[0]))

    let notices = try JSONDecoder().decode([TRPendingNotification].self, from: Data(#"""
    [
        {"id":"1","title":"리셋권 · alice@example.org","body":"Reset bob@example.org","action":"open_dashboard"},
        {"id":"2","title":"Priority","body":"","action":"open_dashboard"},
        {"id":"3","title":"Update","body":"","action":"open_update"},
        {"id":"4","title":"Automatic account switching","body":"","action":"switch_account:codex:backup"},
        {"id":"5","title":"Sessions","body":"","action":"open_sessions"},
        {"id":"6","title":"Sessions","body":"","action":"open_sessions"},
        {"id":"7","title":"Thread","body":"","action":"open_thread:abc"},
        {"id":"8","title":"✅ Done · Private Project","body":"Private Project prompt","created_at_ms":68,"action":"open_session_chat","session_target":{
            "provider":"codex","session_id":"fixture","resume_id":"native","cwd":"/tmp/Private Project","bundle_id":"native.app",
            "deep_link_url":"codex://secret-link","claude_profile_dir":"/tmp/profile"
        }}
    ]
    """#.utf8))
    let batch = AppDelegate.notificationBatch(notices, privacyMode: true, accounts: [])
    precondition(batch.requests.map(\.content.threadIdentifier) == ["nocap.auto_redeem", "nocap.quota", "nocap.system",
                                                                   "nocap.system", "nocap.session", "nocap.session", "nocap.session"])
    precondition(batch.requests[0].trigger == nil && batch.requests[4].identifier == "6")
    precondition((batch.requests[1].trigger as? UNTimeIntervalNotificationTrigger)?.timeInterval == 0.8)
    precondition((batch.requests[2].trigger as? UNTimeIntervalNotificationTrigger)?.timeInterval == 1.6)
    let payload = try JSONEncoder().encode(batch.live)
    let liveEntries = try JSONSerialization.jsonObject(with: payload) as! [[String: Any]]
    precondition(liveEntries.count == notices.count)
    precondition(liveEntries[0] as? [String: String] == ["id": "1", "title": "리셋권 · a***@example.org", "body": "Reset b***@example.org", "action": "open_dashboard"])
    precondition(batch.requests[0].content.title == batch.live[0].title && batch.requests[0].content.body == batch.live[0].body)
    precondition(liveEntries[6]["action"] as? String == "open_thread:abc" && liveEntries[6]["session_target"] == nil)
    precondition(liveEntries[7]["session_target"] as? [String: String] == ["provider":"codex", "session_id":"fixture", "resume_id":"native"])
    precondition(liveEntries[7]["created_at_ms"] as? String == "68")
    precondition(!String(decoding: payload, as: UTF8.self).contains("Private Project"))
    let sessionInfo = batch.requests.last!.content.userInfo
    precondition(sessionInfo["deep_link_url"] as? String == "codex://secret-link")
    precondition(AppDelegate.sessionWebAction(sessionInfo).script.contains(#"__nocapOpenSession("codex", "fixture", "native")"#))
    precondition(AppDelegate.sessionWebAction(["action":"open_session_chat", "provider":"claude", "session_id":"chat"]).script.contains(#"__nocapOpenSession("claude", "chat", undefined)"#))
    precondition(AppDelegate.sessionWebAction(["action":"open_session_chat", "provider":"other", "session_id":"chat"]) == .sessions)
    precondition(AppDelegate.sessionWebAction(["action":"open_session_chat", "provider":"codex", "session_id":"/tmp/secret"]) == .sessions)
    testLiveDelivery(notices[7], next: notices[6])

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
    precondition(WebNavigationDelegate().responds(to: #selector(WKUIDelegate.webView(_:runOpenPanelWith:initiatedByFrame:completionHandler:))))

    let arDashJSON = #"{"recommendations":[],"accounts":[],"keep_awake_for_banked_redeem":true,"auto_redeem_status":{"armed_count":2,"keep_awake_active":true,"next_account_label":"alice@example.com","next_provider":"claude","next_trigger_at":"2026-12-10T10:30:00Z"}}"#
    let arDash = try JSONDecoder().decode(TRDashboard.self, from: Data(arDashJSON.utf8))
    let nowRef = parseISO8601Date("2026-12-10T10:00:00Z")!
    let copy = autoRedeemPopoverCopy(arDash, now: nowRef, maskEmails: true)!
    precondition(copy.keepAwake && copy.title.contains("×2") && copy.title.contains("30m") && copy.title.contains("a***@example.com") && copy.detail.contains("lid-close"))
    let emptyDash = try JSONDecoder().decode(TRDashboard.self, from: Data(#"{"recommendations":[],"accounts":[]}"#.utf8))
    precondition(autoRedeemPopoverCopy(emptyDash, now: nowRef) == nil)

    func attemptDashboard(armed: Int, outcome: String = "redeemed", provider: String = "codex") throws -> TRDashboard {
        let json = #"""
        {"recommendations":[],"accounts":[],"auto_redeem_status":{
            "armed_count":\#(armed),"keep_awake_active":false,"last_attempt_at":"2026-12-10T09:55:00Z",
            "last_attempt_outcome":"\#(outcome)","last_attempt_provider":"\#(provider)","last_attempt_account_label":"alice@example.org",
            "last_attempt_credit_label":"5h credit","last_attempt_detail":"Reset for bob@example.org"
        }}
        """#
        return try JSONDecoder().decode(TRDashboard.self, from: Data(json.utf8))
    }
    let completed = try attemptDashboard(armed: 0)
    let summary = autoRedeemPopoverCopy(completed, now: nowRef, maskEmails: true)!
    precondition(!summary.keepAwake && summary.recentOutcome == "redeemed")
    precondition(summary.title == "Auto-redeem completed · OpenAI Codex · a***@example.org")
    precondition(summary.detail == "5h credit · Reset for b***@example.org · 5m ago")
    let style = autoRedeemBannerStyle(armed: 0, keepAwake: summary.keepAwake, recentOutcome: summary.recentOutcome)
    precondition(style.color == NocapPalette.green && style.icon == "checkmark.circle.fill")
    let attemptTime = nowRef.addingTimeInterval(-300)
    precondition(autoRedeemPopoverCopy(completed, now: attemptTime.addingTimeInterval(-1)) == nil)
    precondition(autoRedeemPopoverCopy(completed, now: attemptTime, maskEmails: false)?.title.contains("alice@example.org") == true)
    precondition(autoRedeemPopoverCopy(completed, now: attemptTime.addingTimeInterval(21600)) != nil)
    precondition(autoRedeemPopoverCopy(completed, now: attemptTime.addingTimeInterval(21601)) == nil)
    precondition(autoRedeemPopoverCopy(completed, now: attemptTime.addingTimeInterval(8 * 3600)) == nil)
    let armed = try attemptDashboard(armed: 1, provider: "claude")
    let armedCopy = autoRedeemPopoverCopy(armed, now: nowRef, maskEmails: true)!
    precondition(armedCopy.title.contains("armed ×1") && armedCopy.detail.contains("lid-close"))
    precondition(armedCopy.detail.contains("Last auto-redeem succeeded · Reset for b***@example.org"))
    precondition(autoRedeemBannerStyle(armed: 1, keepAwake: false, recentOutcome: armedCopy.recentOutcome).color == NocapPalette.amber)
    for count in [0, 1] {
        let json = #"""
        {"recommendations":[],"accounts":[],"auto_redeem_status":{
            "armed_count":\#(count),"keep_awake_active":false,"next_account_label":"Client Acme","next_provider":"claude",
            "last_attempt_at":"2026-12-10T09:55:00Z","last_attempt_outcome":"redeemed","last_attempt_provider":"claude",
            "last_attempt_account_label":"Client Acme","last_attempt_detail":"Reset for Client Acme"
        }}
        """#
        let dash = try JSONDecoder().decode(TRDashboard.self, from: Data(json.utf8))
        let masked = autoRedeemPopoverCopy(dash, now: nowRef, maskEmails: true)!
        let visible = autoRedeemPopoverCopy(dash, now: nowRef, maskEmails: false)!
        precondition(!masked.title.contains("Acme") && !masked.detail.contains("Acme"))
        precondition(masked.title.contains("L Account") && masked.detail.contains("L Account"))
        precondition(visible.title.contains("Client Acme") && visible.detail.contains("Client Acme"))
    }
    for (outcome, color) in [("failed", NocapPalette.red), ("missed", NocapPalette.red), ("skipped", NocapPalette.amber)] {
        let dash = try attemptDashboard(armed: 0, outcome: outcome, provider: "claude")
        let result = autoRedeemPopoverCopy(dash, now: nowRef, maskEmails: true)!
        precondition(result.recentOutcome == outcome && result.title.contains(outcome) && result.title.contains("Claude"))
        precondition(autoRedeemBannerStyle(armed: 0, keepAwake: false, recentOutcome: result.recentOutcome).color == color)
    }
    let deferredDash = try attemptDashboard(armed: 0, outcome: "deferred")
    precondition(autoRedeemPopoverCopy(deferredDash, now: nowRef) == nil)

    precondition(resolvedNotificationDrainInterval(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false, isUIVisible: true) == 15)
    precondition(resolvedNotificationDrainInterval(isSystemAsleep: true, isScreenAsleep: false, isSessionLocked: false, isUIVisible: true) == 0)
    precondition(resolvedNotificationDrainInterval(isSystemAsleep: false, isScreenAsleep: false, isSessionLocked: true, isUIVisible: false) == 0)
    precondition(resolvedNotificationDrainInterval(isSystemAsleep: false, isScreenAsleep: false, isSessionLocked: false, isUIVisible: true) == 3)
    precondition(resolvedNotificationDrainInterval(isSystemAsleep: false, isScreenAsleep: false, isSessionLocked: false, isUIVisible: false) == 5)
    precondition(resolvedUIVisibility(isPopoverShown: false, isWindowVisible: true, isMiniaturized: false, isOccluded: false, keepAwakeForBankedRedeem: false))
    precondition(!resolvedUIVisibility(isPopoverShown: false, isWindowVisible: true, isMiniaturized: false, isOccluded: true, keepAwakeForBankedRedeem: false))
    precondition(!resolvedUIVisibility(isPopoverShown: false, isWindowVisible: true, isMiniaturized: true, isOccluded: false, keepAwakeForBankedRedeem: false))
    precondition(!resolvedUIVisibility(isPopoverShown: false, isWindowVisible: false, isMiniaturized: false, isOccluded: false, keepAwakeForBankedRedeem: false))
    precondition(resolvedUIVisibility(isPopoverShown: true, isWindowVisible: false, isMiniaturized: false, isOccluded: true, keepAwakeForBankedRedeem: false))
    // A close banked redeem keeps a covered window active, but does not change closed or minimized windows.
    precondition(resolvedUIVisibility(isPopoverShown: false, isWindowVisible: true, isMiniaturized: false, isOccluded: true, keepAwakeForBankedRedeem: true))
    precondition(!resolvedUIVisibility(isPopoverShown: false, isWindowVisible: true, isMiniaturized: true, isOccluded: true, keepAwakeForBankedRedeem: true))
    precondition(!resolvedUIVisibility(isPopoverShown: false, isWindowVisible: false, isMiniaturized: false, isOccluded: true, keepAwakeForBankedRedeem: true))
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false, isUIVisible: false, isKeepAwakeNeeded: true, keepAwakeForBankedRedeem: true).interval == 60)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: false, isSessionLocked: true, isUIVisible: false, isKeepAwakeNeeded: true, keepAwakeForBankedRedeem: true).interval == 60)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false, isUIVisible: false, isKeepAwakeNeeded: true, keepAwakeForBankedRedeem: false).interval == 120)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false, isUIVisible: false, isKeepAwakeNeeded: false, keepAwakeForBankedRedeem: false, hasArmedBankedRedeem: true).interval == 120)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: false, isSessionLocked: true, isUIVisible: false, isKeepAwakeNeeded: false, keepAwakeForBankedRedeem: false, hasArmedBankedRedeem: true).interval == 120)
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: true, isSessionLocked: false, isUIVisible: false, isKeepAwakeNeeded: false, keepAwakeForBankedRedeem: false, hasArmedBankedRedeem: false).interval == nil)
    // Scheduled bots keep the 120s locked-screen poll going without holding the Mac awake.
    precondition(resolvedPollCadence(isSystemAsleep: false, isScreenAsleep: false, isSessionLocked: true, isUIVisible: false, isKeepAwakeNeeded: false, keepAwakeForBankedRedeem: false, hasScheduledBots: true).interval == 120)
    let scheduledBotsPayload = try JSONDecoder().decode(
        TRBotsListResponse.self,
        from: Data(#"{"bots":[{"spec":{"enabled":true},"status":"idle","next_run_at":"2026-12-25T12:00:00Z"}],"active_run_count":0,"pending_needs_you_count":0}"#.utf8)
    )
    let schedStore = RadarStore()
    var schedEvents = 0
    schedStore.onKeepAwakeChange = { _ in schedEvents += 1 }
    schedStore.applyBotsOutcome(.updated(scheduledBotsPayload))
    precondition(schedStore.hasScheduledBots && !schedStore.isKeepAwakeNeeded && schedEvents == 1)
    schedStore.applyBotsOutcome(.failed(URLError(.cannotConnectToHost)))
    precondition(schedStore.hasScheduledBots && schedEvents == 1)
    let disabledBotsPayload = try JSONDecoder().decode(
        TRBotsListResponse.self,
        from: Data(#"{"bots":[{"spec":{"enabled":false},"status":"paused","next_run_at":"2026-12-25T12:00:00Z"},{"spec":{"enabled":true},"status":"idle","next_run_at":null}],"active_run_count":0,"pending_needs_you_count":0}"#.utf8)
    )
    schedStore.applyBotsOutcome(.updated(disabledBotsPayload))
    precondition(!schedStore.hasScheduledBots && schedEvents == 2)
}
// Run a harmless stand-in for the server from a short-lived intermediate process.
// No real listener, state, background job or running app is involved.
if CommandLine.arguments.count == 3 && CommandLine.arguments[1] == "--test-server-parent" {
    let process = AppDelegate.desktopServerProcess(URL(fileURLWithPath: "/bin/sh"),
        environment: AppDelegate.backendEnvironment(["NOCAP_PARENT_PID": "100"], axTrusted: false))
    process.arguments = ["-c", #"sleep 0.25; test -z "$NOCAP_PARENT_PID" && test "$NOCAP_DESKTOP_SERVER" = 1 && printf running > "$1""#, "test", CommandLine.arguments[2]]
    try process.run()
    exit(0)
}
private func testDetachedBackend() throws {
    let suite = "nocap.shell.adoption.\(UUID().uuidString)"
    let defaults = UserDefaults(suiteName: suite)!
    defer { defaults.removePersistentDomain(forName: suite) }
    let key = DesktopServerIdentity.key
    let binary = URL(fileURLWithPath: CommandLine.arguments[0])
    let current = DesktopServerIdentity(pid: getpid(), binary: binary)!
    let attached = NocapHealth(app: "nocap", ok: true, pid: getpid(), version: nil, ui_ok: true, active_work: false, desktop_server: false)
    attached.rememberBundledServer(at: binary, defaults: defaults)
    let reconnected = NocapHealth(app: "nocap", ok: true, pid: getpid(), version: nil, ui_ok: true, active_work: true, desktop_server: true)
    reconnected.rememberBundledServer(at: URL(fileURLWithPath: "/bin/sh"), defaults: defaults)
    precondition(defaults.dictionary(forKey: key) == nil)
    reconnected.rememberBundledServer(at: binary, defaults: defaults)
    precondition(defaults.dictionary(forKey: key) as? [String: String] == current.record)
    precondition(!reconnected.mayStop(expected: getpid(), updating: false, owned: true))
    defaults.set(["process": current.process, "file": "before-swap"], forKey: key)
    reconnected.rememberBundledServer(at: binary, defaults: defaults)
    precondition(current.hasReplacedBinary(defaults.dictionary(forKey: key)))

    let marker = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: marker) }
    try Data("old".utf8).write(to: marker)
    let beforeSwap = DesktopServerIdentity(pid: getpid(), binary: marker)!
    try Data("new".utf8).write(to: marker, options: .atomic)
    let afterSwap = DesktopServerIdentity(pid: getpid(), binary: marker)!
    precondition(afterSwap.hasReplacedBinary(beforeSwap.record))
    let parent = Process()
    parent.executableURL = URL(fileURLWithPath: CommandLine.arguments[0])
    parent.arguments = ["--test-server-parent", marker.path]
    try parent.run()
    parent.waitUntilExit()
    precondition(parent.terminationStatus == 0)
    for _ in 0..<80 {
        if (try? String(contentsOf: marker, encoding: .utf8)) == "running" { return }
        Thread.sleep(forTimeInterval: 0.05)
    }
    preconditionFailure("The server must outlive its launching GUI")
}
try testDetachedBackend()
try testNativeShell()
#else
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = AppDelegate()
app.delegate = delegate
app.run()
#endif
