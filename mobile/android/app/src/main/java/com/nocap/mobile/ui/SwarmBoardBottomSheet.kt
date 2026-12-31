package com.nocap.mobile.ui

import android.text.format.DateUtils
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.nocap.mobile.R
import com.nocap.mobile.core.Provider
import java.time.OffsetDateTime
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
internal data class SwarmBoardSnapshot(
    val available: Boolean = false,
    @SerialName("swarm_id") val swarmId: String? = null,
    val title: String? = null,
    val backend: String? = null,
    @SerialName("created_at") val createdAt: String? = null,
    val head: Long = 0L,
    val plan: SwarmPlanSnapshot? = null,
    val members: List<SwarmMemberSnapshot> = emptyList(),
    val board: List<SwarmBoardPostSnapshot> = emptyList(),
)

@Serializable
internal data class SwarmPlanSnapshot(
    val goal: SwarmGoalSnapshot? = null,
    val tasks: Map<String, String> = emptyMap(),
    val threads: List<SwarmThreadGroupSnapshot> = emptyList(),
)

@Serializable
internal data class SwarmGoalSnapshot(
    val title: String = "",
    val line: String = "",
)

@Serializable
internal data class SwarmThreadGroupSnapshot(
    val id: String = "",
    val title: String = "",
    val goal: String = "",
    val tasks: List<String> = emptyList(),
)

@Serializable
internal data class SwarmMemberSnapshot(
    val name: String = "",
    @SerialName("conversation_id") val conversationId: String? = null,
    val role: String = "worker",
    val model: String? = null,
    @SerialName("workspace_mode") val workspaceMode: String? = null,
    val state: String = "waiting",
    val killed: Boolean = false,
    @SerialName("last_read_seq") val lastReadSeq: Long = 0L,
    @SerialName("wait_since") val waitSince: Long? = null,
    @SerialName("last_post_seq") val lastPostSeq: Long? = null,
    @SerialName("last_post_time") val lastPostTime: String? = null,
    val task: String? = null,
)

@Serializable
internal data class SwarmBoardPostSnapshot(
    val seq: Long = 0L,
    val agent: String = "",
    val text: String = "",
    val time: String? = null,
    val kind: String? = null,
    val mentions: List<String> = emptyList(),
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SwarmBoardBottomSheet(
    sessionId: String,
    provider: Provider,
    skin: ProviderChatSkin,
    studio: NocapViewModel,
    onOpenConversation: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    val korean = LocalConfiguration.current.locales[0].language == "ko"
    var snapshot by remember(sessionId, provider) { mutableStateOf<SwarmBoardSnapshot?>(null) }
    var loading by remember(sessionId, provider) { mutableStateOf(true) }
    var error by remember(sessionId, provider) { mutableStateOf<String?>(null) }
    var refreshTick by remember(sessionId, provider) { mutableIntStateOf(0) }
    var selectedTab by rememberSaveable(sessionId) { mutableIntStateOf(0) }

    LaunchedEffect(sessionId, provider, refreshTick) {
        loading = true
        error = null
        studio.fetchSwarmSnapshot(provider, sessionId)
            .onSuccess { loaded ->
                snapshot = loaded
                loading = false
            }
            .onFailure { failure ->
                error = failure.message ?: "swarm_load_failed"
                loading = false
            }
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = skin.sheet,
        contentColor = skin.ink,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .fillMaxHeight(0.88f)
                .navigationBarsPadding()
                .padding(horizontal = 16.dp, vertical = 6.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            val snap = snapshot
            val title = snap?.title?.takeIf { it.isNotBlank() }
                ?: snap?.plan?.goal?.title?.takeIf { it.isNotBlank() }
                ?: if (korean) "스웜 보드" else "Swarm Board"
            val goalLine = snap?.plan?.goal?.line?.takeIf { it.isNotBlank() }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.Top,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                    Text(
                        text = title,
                        style = MaterialTheme.typography.titleLarge,
                        fontFamily = skin.titleFont,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (goalLine != null) {
                        Text(
                            text = goalLine,
                            style = MaterialTheme.typography.bodySmall,
                            color = skin.inkMuted,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                IconButton(
                    onClick = { refreshTick++ },
                    enabled = !loading,
                ) {
                    if (loading && snap != null) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(18.dp),
                            strokeWidth = 2.dp,
                            color = skin.accentInk,
                        )
                    } else {
                        Icon(
                            imageVector = Icons.Default.Refresh,
                            contentDescription = if (korean) "새로고침" else "Refresh",
                            tint = skin.ink,
                        )
                    }
                }
                IconButton(onClick = onDismiss) {
                    Icon(
                        imageVector = Icons.Default.Close,
                        contentDescription = stringResource(R.string.close),
                        tint = skin.inkMuted,
                    )
                }
            }

            if (snap != null && snap.available) {
                val workingCount = remember(snap.members) {
                    snap.members.count { !it.killed && it.state.equals("working", ignoreCase = true) }
                }
                val messageCount = maxOf(snap.head, snap.board.size.toLong())
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Pill(
                        text = if (korean) "멤버 ${snap.members.size}" else "${snap.members.size} members",
                        color = skin.inkMuted,
                    )
                    Pill(
                        text = if (korean) "작업 중 $workingCount" else "$workingCount working",
                        color = if (workingCount > 0) StatusColors.ink(AgentInboxStatus.Working, skin.dark) else skin.inkMuted,
                        dot = workingCount > 0,
                    )
                    Pill(
                        text = if (korean) "메시지 $messageCount" else "$messageCount messages",
                        color = skin.accentInk,
                    )
                    snap.backend?.takeIf { it.isNotBlank() }?.let { backend ->
                        Pill(text = backend, color = skin.inkMuted)
                    }
                }

                PrimaryTabRow(
                    selectedTabIndex = selectedTab,
                    containerColor = Color.Transparent,
                    contentColor = skin.accentInk,
                    divider = { HorizontalDivider(color = skin.divider) },
                ) {
                    Tab(
                        selected = selectedTab == 0,
                        onClick = { selectedTab = 0 },
                        text = {
                            Text(
                                text = if (korean) "개요" else "Overview",
                                fontWeight = if (selectedTab == 0) FontWeight.SemiBold else FontWeight.Medium,
                            )
                        },
                    )
                    Tab(
                        selected = selectedTab == 1,
                        onClick = { selectedTab = 1 },
                        text = {
                            Text(
                                text = if (korean) "보드 (${snap.board.size})" else "Board (${snap.board.size})",
                                fontWeight = if (selectedTab == 1) FontWeight.SemiBold else FontWeight.Medium,
                            )
                        },
                    )
                }
            } else {
                HorizontalDivider(color = skin.divider)
            }

            if (error != null && snap != null) {
                Surface(
                    shape = RoundedCornerShape(10.dp),
                    color = MaterialTheme.colorScheme.errorContainer,
                    contentColor = MaterialTheme.colorScheme.onErrorContainer,
                ) {
                    Text(
                        text = errorText(error.orEmpty()),
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 8.dp),
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }

            Box(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
            ) {
                when {
                    loading && snap == null -> {
                        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                            CircularProgressIndicator(color = skin.accentInk)
                        }
                    }
                    error != null && snap == null -> {
                        Column(
                            modifier = Modifier
                                .fillMaxSize()
                                .padding(24.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterVertically),
                        ) {
                            Text(
                                text = errorText(error.orEmpty()),
                                style = MaterialTheme.typography.bodyMedium,
                                color = MaterialTheme.colorScheme.error,
                            )
                            OutlinedButton(onClick = { refreshTick++ }) {
                                Text(if (korean) "다시 시도" else "Retry")
                            }
                        }
                    }
                    snap == null || !snap.available -> {
                        Column(
                            modifier = Modifier
                                .fillMaxSize()
                                .padding(24.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterVertically),
                        ) {
                            Text(
                                text = if (korean) "이 세션에 활성 스웜 보드가 없어요." else "No active swarm board found for this session.",
                                style = MaterialTheme.typography.bodyMedium,
                                color = skin.inkMuted,
                            )
                            OutlinedButton(onClick = { refreshTick++ }) {
                                Text(if (korean) "새로고침" else "Refresh")
                            }
                        }
                    }
                    selectedTab == 0 -> {
                        SwarmOverviewList(
                            snapshot = snap,
                            skin = skin,
                            korean = korean,
                            onOpenConversation = onOpenConversation,
                        )
                    }
                    else -> {
                        SwarmBoardMessageList(
                            posts = snap.board,
                            skin = skin,
                            korean = korean,
                        )
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SwarmOverviewList(
    snapshot: SwarmBoardSnapshot,
    skin: ProviderChatSkin,
    korean: Boolean,
    onOpenConversation: (String) -> Unit,
) {
    val threads = snapshot.plan?.threads.orEmpty()
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(top = 4.dp, bottom = 20.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (threads.isNotEmpty()) {
            item(key = "section:threads") {
                SwarmSectionLabel(
                    text = if (korean) "작업 그룹 (${threads.size})" else "Outcome Groups (${threads.size})",
                    color = skin.inkMuted,
                )
            }
            items(threads, key = { "group:${it.id.ifBlank { it.title }}" }) { group ->
                Surface(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(12.dp),
                    color = MaterialTheme.colorScheme.surfaceContainerLow,
                    border = BorderStroke(1.dp, skin.divider),
                ) {
                    Column(
                        modifier = Modifier.padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = group.title.ifBlank { group.id },
                            style = MaterialTheme.typography.titleSmall,
                            fontWeight = FontWeight.SemiBold,
                            color = skin.ink,
                        )
                        if (group.goal.isNotBlank()) {
                            Text(
                                text = group.goal,
                                style = MaterialTheme.typography.bodySmall,
                                color = skin.inkMuted,
                            )
                        }
                        if (group.tasks.isNotEmpty()) {
                            FlowRow(
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                group.tasks.forEach { assignee ->
                                    Surface(
                                        shape = RoundedCornerShape(6.dp),
                                        color = skin.accent.copy(alpha = 0.12f),
                                    ) {
                                        Text(
                                            text = "@$assignee",
                                            modifier = Modifier.padding(horizontal = 7.dp, vertical = 2.dp),
                                            style = MaterialTheme.typography.labelSmall,
                                            fontFamily = FontFamily.Monospace,
                                            color = skin.accentInk,
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        item(key = "section:members") {
            SwarmSectionLabel(
                text = if (korean) "로스터 (${snapshot.members.size})" else "Roster (${snapshot.members.size})",
                color = skin.inkMuted,
                modifier = if (threads.isNotEmpty()) Modifier.padding(top = 6.dp) else Modifier,
            )
        }

        if (snapshot.members.isEmpty()) {
            item(key = "members:empty") {
                Text(
                    text = if (korean) "등록된 멤버가 없어요." else "No swarm members yet.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = skin.inkMuted,
                    modifier = Modifier.padding(vertical = 8.dp),
                )
            }
        } else {
            items(snapshot.members, key = { "member:${it.name}" }) { member ->
                SwarmMemberCard(
                    member = member,
                    head = snapshot.head,
                    skin = skin,
                    korean = korean,
                    onOpenConversation = onOpenConversation,
                )
            }
        }
    }
}

@Composable
private fun SwarmMemberCard(
    member: SwarmMemberSnapshot,
    head: Long,
    skin: ProviderChatSkin,
    korean: Boolean,
    onOpenConversation: (String) -> Unit,
) {
    val stateLower = member.state.lowercase()
    val stateColor = when {
        member.killed || stateLower == "killed" -> MaterialTheme.colorScheme.error
        stateLower == "working" -> StatusColors.ink(AgentInboxStatus.Working, skin.dark)
        stateLower == "waiting" -> StatusColors.ink(AgentInboxStatus.DoneUnread, skin.dark)
        else -> skin.inkMuted
    }
    val stateLabel = when {
        member.killed || stateLower == "killed" -> if (korean) "종료됨" else "killed"
        stateLower == "working" -> if (korean) "작업 중" else "working"
        stateLower == "waiting" -> if (korean) "대기 중" else "waiting"
        stateLower == "stopped" -> if (korean) "중지됨" else "stopped"
        else -> member.state
    }
    val cid = member.conversationId?.trim()?.takeIf { it.isNotEmpty() }

    Surface(
        onClick = { if (cid != null) onOpenConversation(cid) },
        enabled = cid != null,
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        border = BorderStroke(1.dp, if (stateLower == "working") stateColor.copy(alpha = 0.45f) else skin.divider),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Surface(
                        modifier = Modifier.size(8.dp),
                        shape = CircleShape,
                        color = stateColor,
                    ) {}
                    Text(
                        text = "@${member.name}",
                        modifier = Modifier.weight(1f, fill = false),
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.SemiBold,
                        color = skin.ink,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (member.role.equals("coordinator", ignoreCase = true)) {
                        Pill(
                            text = if (korean) "코디네이터" else "coordinator",
                            color = skin.accentInk,
                        )
                    }
                }
                Pill(text = stateLabel, color = stateColor)
            }

            val metaParts = buildList {
                member.model?.takeIf { it.isNotBlank() }?.let { add(it) }
                if (head > 0L) {
                    val readText = if (korean) "읽음 #${member.lastReadSeq}/#$head" else "read #${member.lastReadSeq}/#$head"
                    add(readText)
                }
                member.lastPostSeq?.let { seq ->
                    add(if (korean) "최근 글 #$seq" else "last #$seq")
                }
                member.workspaceMode?.takeIf { it.isNotBlank() }?.let { add(it) }
            }
            if (metaParts.isNotEmpty()) {
                Text(
                    text = metaParts.joinToString(" · "),
                    style = MaterialTheme.typography.labelSmall,
                    color = skin.inkMuted,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            member.task?.takeIf { it.isNotBlank() }?.let { task ->
                Text(
                    text = task,
                    style = MaterialTheme.typography.bodySmall,
                    color = skin.ink,
                )
            }

            if (cid != null) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.End,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    TextButton(
                        onClick = { onOpenConversation(cid) },
                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                        colors = ButtonDefaults.textButtonColors(contentColor = skin.accentInk),
                    ) {
                        Text(
                            text = if (korean) "대화 보기" else "View Chat",
                            style = MaterialTheme.typography.labelMedium,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Spacer(Modifier.width(4.dp))
                        Icon(
                            imageVector = Icons.AutoMirrored.Filled.ArrowForward,
                            contentDescription = null,
                            modifier = Modifier.size(15.dp),
                        )
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SwarmBoardMessageList(
    posts: List<SwarmBoardPostSnapshot>,
    skin: ProviderChatSkin,
    korean: Boolean,
) {
    if (posts.isEmpty()) {
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            Text(
                text = if (korean) "아직 보드 메시지가 없어요." else "No board messages yet.",
                style = MaterialTheme.typography.bodyMedium,
                color = skin.inkMuted,
            )
        }
        return
    }
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(top = 4.dp, bottom = 20.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        items(posts, key = { "post:${it.seq}:${it.agent}" }) { post ->
            Surface(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
                color = MaterialTheme.colorScheme.surfaceContainerLow,
                border = BorderStroke(1.dp, skin.divider),
            ) {
                Column(
                    modifier = Modifier.padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Row(
                            modifier = Modifier.weight(1f),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Surface(
                                shape = RoundedCornerShape(6.dp),
                                color = skin.inkMuted.copy(alpha = 0.12f),
                            ) {
                                Text(
                                    text = "#${post.seq}",
                                    modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp),
                                    style = MaterialTheme.typography.labelSmall,
                                    fontFamily = FontFamily.Monospace,
                                    color = skin.inkMuted,
                                )
                            }
                            Text(
                                text = "@${post.agent}",
                                style = MaterialTheme.typography.labelLarge,
                                fontWeight = FontWeight.SemiBold,
                                color = skin.accentInk,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f, fill = false),
                            )
                            post.kind?.takeIf { it.isNotBlank() }?.let { kind ->
                                Pill(text = kind, color = skin.inkMuted)
                            }
                        }
                        swarmRelativeTime(post.time)?.let { ago ->
                            Text(
                                text = ago,
                                style = MaterialTheme.typography.labelSmall,
                                color = skin.inkMuted,
                                maxLines = 1,
                            )
                        }
                    }

                    if (post.mentions.isNotEmpty()) {
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            post.mentions.forEach { target ->
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = skin.accent.copy(alpha = 0.10f),
                                ) {
                                    Text(
                                        text = "@$target",
                                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 1.dp),
                                        style = MaterialTheme.typography.labelSmall,
                                        fontFamily = FontFamily.Monospace,
                                        color = skin.accentInk,
                                    )
                                }
                            }
                        }
                    }

                    if (post.text.isNotBlank()) {
                        MarkdownText(
                            text = post.text,
                            style = MaterialTheme.typography.bodyMedium,
                            skin = skin,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SwarmSectionLabel(text: String, color: Color, modifier: Modifier = Modifier) {
    Text(
        text = text,
        modifier = modifier.padding(horizontal = 2.dp),
        style = MaterialTheme.typography.labelMedium,
        fontWeight = FontWeight.SemiBold,
        color = color,
    )
}

@Composable
private fun swarmRelativeTime(timestamp: String?): String? {
    val then = remember(timestamp) {
        timestamp?.let { runCatching { OffsetDateTime.parse(it).toInstant().toEpochMilli() }.getOrNull() }
    } ?: return null
    val now = System.currentTimeMillis()
    if (now - then < 60_000L) return stringResource(R.string.just_now)
    return DateUtils.getRelativeTimeSpanString(
        then,
        now,
        DateUtils.MINUTE_IN_MILLIS,
        DateUtils.FORMAT_ABBREV_RELATIVE,
    ).toString()
}
