package com.nocap.mobile.ui.bots

import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalConfiguration
import com.nocap.mobile.core.*
import java.util.Locale

@Immutable
data class BotsStrings(
    val korean: Boolean,
    val deckTitle: String,
    val tabBots: String,
    val tabNeedsYou: String,
    val refresh: String,
    val refreshing: String,
    val statArmed: String,
    val statRunning: String,
    val statGated: String,
    val statNeedsYou: String,
    val scopeViewOnlyBadge: String,
    val scopeViewOnlyHint: String,
    val scopeWriteOnlyBadge: String,
    val scopeWriteOnlyHint: String,
    val scopeApprovalsOnlyBadge: String,
    val scopeApprovalsOnlyHint: String,
    val offlineBadge: String,
    val offlineBanner: String,
    val permReadOnly: String,
    val permWorktree: String,
    val actionDryRun: String,
    val actionSimulating: String,
    val actionRunNow: String,
    val actionRunning: String,
    val actionRunsAndGate: String,
    val actionPause: String,
    val actionEnable: String,
    val scheduleManual: String,
    val nextRunLabel: String,
    val lastRunLabel: String,
    val runsTodayLabel: String,
    val gateFloorLabel: String,
    val emptyBotsTitle: String,
    val emptyBotsBody: String,
    val emptyNeedsYouTitle: String,
    val emptyNeedsYouBody: String,
    val notePlaceholder: String,
    val expiresPrefix: String,
    val expiredBadge: String,
    val branchPrefix: String,
    val diffPreviewLabel: String,
    val sheetTabGate: String,
    val sheetTabRuns: String,
    val simulateGateNow: String,
    val gateAdmittedBadge: String,
    val gateDeniedBadge: String,
    val candidateDeniedBadge: String,
    val privacyMaskedNotice: String,
    val selectedAccountLabel: String,
    val candidatePoolLabel: String,
    val surplusLabel: String,
    val protectedFloorLabel: String,
    val session5hHeadroomLabel: String,
    val quotaAgeLabel: String,
    val nextScheduledLabel: String,
    val noDryRunYet: String,
    val emptyRunsBody: String,
    val exitCodePrefix: String,
    val redactionsPrefix: String,
    val outputHeading: String,
    val diffHeading: String,
    val closeLabel: String,
    val runTriggeredNotice: String,
    val botEnabledNotice: String,
    val botPausedNotice: String,
    val decisionRecordedNotice: String,
) {
    fun statusLabel(status: BotStatusKind): String = when (status) {
        BotStatusKind.Idle -> if (korean) "대기" else "ARMED"
        BotStatusKind.Running -> if (korean) "실행 중" else "RUNNING"
        BotStatusKind.Paused -> if (korean) "일시정지" else "PAUSED"
        BotStatusKind.BlockedByGate -> if (korean) "게이트 보류" else "GATED"
        BotStatusKind.NeedsYou -> if (korean) "결정 대기" else "NEEDS YOU"
        BotStatusKind.Error -> if (korean) "오류" else "ERROR"
    }

    fun outcomeLabel(outcome: BotRunOutcomeKind?): String = when (outcome) {
        BotRunOutcomeKind.Success -> if (korean) "성공" else "SUCCESS"
        BotRunOutcomeKind.NeedsYou -> if (korean) "결정 대기" else "NEEDS YOU"
        BotRunOutcomeKind.SkippedByGate -> if (korean) "게이트 건너뜀" else "GATED"
        BotRunOutcomeKind.Failed -> if (korean) "실패" else "FAILED"
        BotRunOutcomeKind.TimedOut -> if (korean) "시간 초과" else "TIMEOUT"
        BotRunOutcomeKind.Cancelled -> if (korean) "취소됨" else "CANCELLED"
        null -> "—"
    }

    fun triggerLabel(trigger: BotRunTriggerKind): String = when (trigger) {
        BotRunTriggerKind.Scheduled -> if (korean) "스케줄" else "SCHEDULED"
        BotRunTriggerKind.CatchUp -> if (korean) "절전 복구 1회" else "CATCH-UP"
        BotRunTriggerKind.Manual -> if (korean) "수동 실행" else "MANUAL"
        BotRunTriggerKind.DryRun -> if (korean) "시뮬레이션" else "DRY-RUN"
    }

    fun permissionLabel(permission: BotPermissionKind): String = when (permission) {
        BotPermissionKind.ReadOnly -> permReadOnly
        BotPermissionKind.WorktreeWrite -> permWorktree
    }

    fun truncatedLinesFooter(omittedLines: Int): String =
        if (korean) "… (+${omittedLines}줄)" else "… (+$omittedLines lines)"

    fun admittedCandidateDetail(surplusPct: Double?): String? {
        if (!korean) return null
        val s = surplusPct?.takeIf { it.isFinite() } ?: return null
        val rounded = kotlin.math.round(s).toInt()
        val prefix = if (rounded >= 0) "+" else ""
        return "통과: 보호 하한 대비 잉여 $prefix$rounded%"
    }

    fun resolvedNeedsYouLabel(item: RemoteNeedsYouItem): String {
        val raw = item.resolvedAction?.trim()?.takeIf { it.isNotEmpty() }
        if (raw != null) {
            val matched = item.suggestedActions.firstOrNull { it.id.equals(raw, ignoreCase = true) }
            if (matched != null) {
                val localized = matched.localizedLabel(korean).trim()
                if (localized.isNotEmpty()) return localized
            }
            return when (raw.lowercase(Locale.ROOT)) {
                "merge_worktree" -> if (korean) "워크트리 병합됨" else "MERGED"
                "discard_worktree" -> if (korean) "워크트리 폐기됨" else "DISCARDED"
                "acknowledge" -> if (korean) "확인 완료" else "ACKNOWLEDGED"
                "dismiss", "dismissed" -> if (korean) "닫힘" else "DISMISSED"
                "snooze_4h" -> if (korean) "4시간 보류" else "SNOOZED 4H"
                "expired" -> if (korean) "만료됨" else "EXPIRED"
                "resolved" -> if (korean) "처리됨" else "RESOLVED"
                else -> raw.replace('_', ' ')
            }
        }
        return when (item.statusKind) {
            NeedsYouStatusKind.Resolved -> if (korean) "처리됨" else "RESOLVED"
            NeedsYouStatusKind.Dismissed -> if (korean) "닫힘" else "DISMISSED"
            NeedsYouStatusKind.Expired -> if (korean) "만료됨" else "EXPIRED"
            NeedsYouStatusKind.Pending -> if (korean) "결정 대기" else "PENDING"
        }
    }

    fun gateDenyExplanation(rawCode: String?): String {
        if (rawCode.isNullOrBlank()) return ""
        return when (GateDenyReasonKind.fromWire(rawCode)) {
            GateDenyReasonKind.QuotaDepletedOrBankedTrap ->
                if (korean) "실제 잔여 쿼터 0% (만료 임박 리셋권만으로는 봇 실행 불가)"
                else "0% active quota (expiring banked reset cannot fund bot runs)"
            GateDenyReasonKind.BelowProtectedCapacity ->
                if (korean) "보호 용량(Protected Capacity) + 안전 여유분 미달"
                else "Below Protected Capacity + safety margin floor"
            GateDenyReasonKind.StaleQuota ->
                if (korean) "쿼터 동기화 데이터가 오래되어 안전을 위해 보류됨"
                else "Quota snapshot is stale; refresh required before dispatch"
            GateDenyReasonKind.UnknownQuota ->
                if (korean) "계정 잔여 쿼터를 확인할 수 없음"
                else "Account remaining quota is unknown"
            GateDenyReasonKind.Session5hHeadroomLow ->
                if (korean) "5시간 세션 잔여 여유분 부족"
                else "5h session headroom is below required threshold"
            GateDenyReasonKind.TriggerConditionUnmet ->
                if (korean) "쿼터 트리거 발동 조건 미충족 (유휴 5h / 리셋권 조건)"
                else "Quota trigger condition not met (idle 5h / expiring credit)"
            GateDenyReasonKind.OutsideActiveHours ->
                if (korean) "설정된 허용 시간대(Active Hours) 외 시간"
                else "Outside configured active hours window"
            GateDenyReasonKind.DailyRunCapReached ->
                if (korean) "일일 최대 실행 횟수 도달"
                else "Daily maximum run cap reached"
            GateDenyReasonKind.DailySpendCapReached ->
                if (korean) "일일 최대 API 지출 한도 도달"
                else "Daily spend cap reached"
            GateDenyReasonKind.AlreadyRunning ->
                if (korean) "이미 실행 중인 봇 작업이 있음"
                else "Bot already has an active run in flight"
            GateDenyReasonKind.InBackoff ->
                if (korean) "연속 실패로 인한 재시도 대기(Backoff) 중"
                else "Cooling down in failure backoff window"
            GateDenyReasonKind.BotDisabled ->
                if (korean) "봇이 일시정지(비활성) 상태임"
                else "Bot is currently paused"
            GateDenyReasonKind.NoMatchingAccounts ->
                if (korean) "조건과 일치하는 활성 계정이 없음"
                else "No enabled accounts match provider/account policy"
            null -> rawCode.replace('_', ' ')
        }
    }

    fun errorMessage(rawError: String?): String {
        val code = rawError?.trim().orEmpty()
        if (code.isEmpty()) return if (korean) "요청을 처리하지 못했습니다." else "Could not complete request."
        GateDenyReasonKind.fromWire(code)?.let { return gateDenyExplanation(it.wireCode) }
        return when (code.lowercase(Locale.ROOT)) {
            "write access required" ->
                if (korean) "쓰기(실행) 권한이 없는 기기입니다. Mac 원격 설정에서 권한을 허용하세요."
                else "Write access required. Enable Chat/Write scope for this device on your Mac."
            "approval access required" ->
                if (korean) "승인 권한이 없는 기기입니다. Mac 원격 설정에서 승인(Approvals) 권한을 허용하세요."
                else "Approval access required. Enable Approvals scope for this device on your Mac."
            "access denied", "http_403" ->
                if (korean) "이 기기에서 허용되지 않은 작업입니다."
                else "Access denied for this paired device."
            "auth_revoked", "unauthorized" ->
                if (korean) "기기 연결이 해제되었습니다. QR 코드로 다시 페어링하세요."
                else "Device authorization revoked. Re-pair via QR code."
            "mac_unreachable" ->
                if (korean) "Mac에 연결할 수 없습니다. 네트워크 또는 Mac 실행 상태를 확인하세요."
                else "Cannot reach your Mac. Check network or verify nocap is running."
            "tls_verification_failed" ->
                if (korean) "TLS 인증서 검증에 실패했습니다."
                else "TLS certificate verification failed."
            "not_found" ->
                if (korean) "대상 봇 또는 항목을 찾을 수 없습니다."
                else "Bot or decision item was not found on Mac."
            else -> code
        }
    }
}

object BotsI18n {
    val English = BotsStrings(
        korean = false,
        deckTitle = "QUOTA-GATED BOTS",
        tabBots = "Bots",
        tabNeedsYou = "Needs You",
        refresh = "SYNC",
        refreshing = "SYNCING",
        statArmed = "ARMED",
        statRunning = "RUNNING",
        statGated = "GATED",
        statNeedsYou = "NEEDS YOU",
        scopeViewOnlyBadge = "VIEW ONLY",
        scopeViewOnlyHint = "Read-only pairing: dry-run simulator and run logs are active; run/toggle and Needs You responses are locked.",
        scopeWriteOnlyBadge = "WRITE ONLY",
        scopeWriteOnlyHint = "Bot run & pause controls are active; Needs You approvals require Approvals scope on Mac.",
        scopeApprovalsOnlyBadge = "APPROVALS ONLY",
        scopeApprovalsOnlyHint = "Needs You responses are active; triggering or pausing bots requires Write scope on Mac.",
        offlineBadge = "OFFLINE",
        offlineBanner = "Offline — waiting for Mac link before mutating bots.",
        permReadOnly = "READ-ONLY",
        permWorktree = "WORKTREE",
        actionDryRun = "DRY-RUN",
        actionSimulating = "CHECKING",
        actionRunNow = "RUN",
        actionRunning = "RUNNING",
        actionRunsAndGate = "GATE & LOGS",
        actionPause = "PAUSE",
        actionEnable = "ARM",
        scheduleManual = "MANUAL",
        nextRunLabel = "NEXT",
        lastRunLabel = "LAST",
        runsTodayLabel = "TODAY",
        gateFloorLabel = "SURPLUS",
        emptyBotsTitle = "No Quota-Gated Bots Configured",
        emptyBotsBody = "Create bots from templates on your Mac desktop console to automate read-only checks or isolated worktree tasks with spare quota.",
        emptyNeedsYouTitle = "Needs You Inbox Clear",
        emptyNeedsYouBody = "Worktree patches and bot findings requiring your decision appear here.",
        notePlaceholder = "Optional note for Mac log...",
        expiresPrefix = "EXPIRES",
        expiredBadge = "EXPIRED",
        branchPrefix = "BRANCH",
        diffPreviewLabel = "REDACTED DIFF PREVIEW",
        sheetTabGate = "QUOTA GATE",
        sheetTabRuns = "RUN HISTORY",
        simulateGateNow = "SIMULATE GATE",
        gateAdmittedBadge = "ADMITTED",
        gateDeniedBadge = "BLOCKED BY GATE",
        candidateDeniedBadge = "DENIED",
        privacyMaskedNotice = "Hidden while privacy mode is on",
        selectedAccountLabel = "SELECTED ROUTE",
        candidatePoolLabel = "CANDIDATE ACCOUNTS",
        surplusLabel = "SURPLUS",
        protectedFloorLabel = "FLOOR",
        session5hHeadroomLabel = "5H",
        quotaAgeLabel = "SYNC AGE",
        nextScheduledLabel = "NEXT SCHEDULED",
        noDryRunYet = "Tap SIMULATE GATE to evaluate live Protected Capacity, 5h headroom, and Banked Reset safety.",
        emptyRunsBody = "No recorded runs for this bot yet.",
        exitCodePrefix = "EXIT",
        redactionsPrefix = "REDACTED",
        outputHeading = "REDACTED OUTPUT",
        diffHeading = "UNIFIED DIFF",
        closeLabel = "CLOSE",
        runTriggeredNotice = "Bot run dispatched on Mac.",
        botEnabledNotice = "Bot armed.",
        botPausedNotice = "Bot paused.",
        decisionRecordedNotice = "Decision sent to Mac.",
    )

    val Korean = BotsStrings(
        korean = true,
        deckTitle = "쿼터 게이트 봇",
        tabBots = "봇 목록",
        tabNeedsYou = "결정 대기",
        refresh = "동기화",
        refreshing = "동기화 중",
        statArmed = "활성",
        statRunning = "실행 중",
        statGated = "게이트 보류",
        statNeedsYou = "결정 대기",
        scopeViewOnlyBadge = "읽기 전용",
        scopeViewOnlyHint = "읽기 전용 기기: 게이트 시뮬레이션 및 실행 로그 조회만 가능하며, 봇 실행/토글 및 결정 응답은 잠겨 있습니다.",
        scopeWriteOnlyBadge = "실행 전용",
        scopeWriteOnlyHint = "봇 즉시 실행 및 일시정지가 가능하며, 결정 대기(Needs You) 응답은 Mac에서 승인 권한 허용이 필요합니다.",
        scopeApprovalsOnlyBadge = "승인 전용",
        scopeApprovalsOnlyHint = "결정 대기(Needs You) 응답이 가능하며, 봇 실행 및 일시정지는 Mac에서 쓰기 권한 허용이 필요합니다.",
        offlineBadge = "오프라인",
        offlineBanner = "오프라인 — Mac 연결이 복구되면 최신 상태와 제어가 활성화됩니다.",
        permReadOnly = "읽기 전용",
        permWorktree = "격리 워크트리",
        actionDryRun = "시뮬레이션",
        actionSimulating = "검증 중",
        actionRunNow = "즉시 실행",
        actionRunning = "실행 중",
        actionRunsAndGate = "게이트 · 로그",
        actionPause = "일시정지",
        actionEnable = "활성화",
        scheduleManual = "수동 전용",
        nextRunLabel = "다음",
        lastRunLabel = "최근",
        runsTodayLabel = "오늘",
        gateFloorLabel = "여유분",
        emptyBotsTitle = "설정된 쿼터 게이트 봇이 없습니다",
        emptyBotsBody = "Mac 데스크톱 콘솔의 템플릿에서 잉여 쿼터로 동작하는 읽기 전용 점검 봇이나 격리 워크트리 봇을 추가하세요.",
        emptyNeedsYouTitle = "대기 중인 결정 항목이 없습니다",
        emptyNeedsYouBody = "격리 워크트리 병합 여부나 확인이 필요한 봇 실행 결과가 여기에 표시됩니다.",
        notePlaceholder = "선택 메모 (Mac 기록용)...",
        expiresPrefix = "만료",
        expiredBadge = "만료됨",
        branchPrefix = "브랜치",
        diffPreviewLabel = "민감정보 마스킹 변경분",
        sheetTabGate = "쿼터 게이트",
        sheetTabRuns = "실행 기록",
        simulateGateNow = "게이트 시뮬레이션",
        gateAdmittedBadge = "실행 허용",
        gateDeniedBadge = "게이트 차단",
        candidateDeniedBadge = "차단",
        privacyMaskedNotice = "프라이버시 모드가 켜져 있어 숨김 처리됨",
        selectedAccountLabel = "선택된 실행 계정",
        candidatePoolLabel = "후보 계정 평가",
        surplusLabel = "잉여분",
        protectedFloorLabel = "보호 하한",
        session5hHeadroomLabel = "5시간",
        quotaAgeLabel = "동기화 경과",
        nextScheduledLabel = "다음 예정 실행",
        noDryRunYet = "게이트 시뮬레이션을 눌러 보호 용량, 5시간 여유분, 리셋권 함정 방지 여부를 실시간 검증하세요.",
        emptyRunsBody = "아직 기록된 실행 내역이 없습니다.",
        exitCodePrefix = "종료코드",
        redactionsPrefix = "마스킹",
        outputHeading = "마스킹된 실행 출력",
        diffHeading = "통합 Diff",
        closeLabel = "닫기",
        runTriggeredNotice = "Mac에서 봇 실행을 시작했습니다.",
        botEnabledNotice = "봇이 활성화되었습니다.",
        botPausedNotice = "봇이 일시정지되었습니다.",
        decisionRecordedNotice = "결정이 Mac에 반영되었습니다.",
    )

    fun forLanguage(korean: Boolean): BotsStrings = if (korean) Korean else English
}

@Composable
fun rememberBotsStrings(): BotsStrings {
    val configuration = LocalConfiguration.current
    val korean = configuration.locales[0]?.language == "ko"
    return remember(korean) { BotsI18n.forLanguage(korean) }
}
