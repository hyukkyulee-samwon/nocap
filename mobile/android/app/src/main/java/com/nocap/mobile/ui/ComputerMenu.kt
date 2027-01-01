package com.nocap.mobile.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.text.DateFormat
import java.util.Date

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ComputerMenu(studio: NocapViewModel, home: Boolean = false, onLeave: () -> Unit = {}) {
    val session by studio.session.collectAsStateWithLifecycle()
    val quotas by studio.quotasUi.collectAsStateWithLifecycle()
    val profile = session.pairedProfile ?: return
    var shown by remember(profile) { mutableStateOf(false) }
    val active = studio.computers.firstOrNull { it.id == profile }
    val showBrand = home && studio.computers.size < 2
    val title = if (showBrand) "nocap" else
        active?.name?.takeUnless { quotas.privacy } ?: tr("컴퓨터", "Computers")
    Row(Modifier.heightIn(min = 48.dp).clickable(onClickLabel = tr("컴퓨터별 세션", "Sessions by computer")) { shown = true },
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        if (!home) Icon(Icons.Default.Computer, null, Modifier.size(18.dp))
        Column(Modifier.weight(1f, fill = false)) {
            Text(title, style = if (home) MaterialTheme.typography.titleLarge else MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.Bold, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (showBrand && betaBuild) InstrumentLabel(tr("베타", "Beta"), color = MaterialTheme.colorScheme.primary)
        }
        Icon(Icons.Default.ExpandMore, tr("컴퓨터 전환", "Switch computer"), Modifier.size(19.dp))
    }
    if (!shown) return
    val current by studio.state.collectAsStateWithLifecycle()
    val index = remember(profile, current.threads, current.recentSessions) { computerIndex(profile, current) }
    LaunchedEffect(profile) { studio.refreshComputers() }
    var rename by remember { mutableStateOf<ComputerSummary?>(null) }
    val canChange = studio.canChangeComputer()
    fun leave() { shown = false; onLeave() }
    ModalBottomSheet(onDismissRequest = { shown = false }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(Modifier.fillMaxWidth().heightIn(max = 650.dp).navigationBarsPadding().padding(horizontal = 16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(tr("컴퓨터별 세션", "Sessions by computer"), Modifier.weight(1f), style = MaterialTheme.typography.titleLarge)
                IconButton(onClick = { studio.refreshComputers() }) {
                    Icon(Icons.Default.Refresh, tr("새로고침", "Refresh"))
                }
            }
            Text(when {
                studio.computerError -> tr("연결 목록을 불러오지 못했습니다.", "Could not load computers.")
                !canChange -> tr("전송 또는 예약이 끝나면 전환할 수 있습니다.", "Finish pending sends and reservations before switching.")
                else -> tr("선택한 컴퓨터에서만 실시간 알림을 받습니다.", "Live alerts follow the selected computer.")
            }, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            LazyColumn(Modifier.weight(1f, fill = false)) {
                for ((position, host) in studio.computers.withIndex()) {
                    val selected = host.id == profile
                    val canOpen = selected || canChange
                    val live = selected && current.connection.status == "connected"
                    val denied = studio.computerDenied[host.id] == true || (selected && current.connection.status == "auth_revoked")
                    val data = if (denied) null else if (live) index else studio.computerIndexes[host.id]
                    val label = when {
                        denied -> tr("접근 불가 · 다시 연결", "Access denied · pair again")
                        live -> tr("실시간", "Live")
                        studio.computerLoading[host.id] == true -> tr("확인 중", "Checking")
                        data == null -> tr("연결해서 확인", "Connect to view")
                        else -> tr("마지막 확인 ", "Last checked ") +
                            DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT).format(Date(data.at))
                    }
                    item(key = host.id) {
                        Row(Modifier.fillMaxWidth().padding(top = 10.dp), verticalAlignment = Alignment.CenterVertically) {
                            Row(Modifier.weight(1f).heightIn(min = 54.dp).clickable(enabled = canOpen) {
                                leave(); studio.selectComputer(host.id)
                            }, verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                                Icon(if (selected) Icons.Default.CheckCircle else Icons.Default.Computer, null, tint = MaterialTheme.colorScheme.primary)
                                Column(Modifier.weight(1f)) {
                                    Text(if (quotas.privacy) tr("컴퓨터 ", "Computer ") + (position + 1) else host.name,
                                        style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    Text(label, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                }
                            }
                            if (!quotas.privacy) IconButton(onClick = { rename = host }) {
                                Icon(Icons.Default.Edit, tr("이름 변경", "Rename"), Modifier.size(18.dp))
                            }
                        }
                    }
                    if (data != null && !quotas.privacy) {
                        items(data.rows.take(5)) { row ->
                            Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(enabled = canOpen) {
                                leave(); studio.selectComputer(host.id, row)
                            }.padding(start = 16.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(9.dp)) {
                                ProviderEmblem(row.provider, size = 18.dp)
                                Text(row.title.ifBlank { row.provider.label }, Modifier.weight(1f), maxLines = 1,
                                    overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyMedium)
                                if (row.status != AgentInboxStatus.Idle) Text(
                                    if (row.status == AgentInboxStatus.NeedsYou) tr("확인 필요", "Needs you") else statusBadgeLabel(row.status),
                                    style = MaterialTheme.typography.labelSmall)
                            }
                        }
                        if (data.rows.size > 5) item {
                            TextButton(enabled = canOpen, onClick = { leave(); studio.selectComputer(host.id) }) {
                                Text(tr("세션 전체 보기", "View all sessions") + "  ›")
                            }
                        }
                    }
                }
            }
            FilledTonalButton(onClick = { leave(); studio.openPairing() }, enabled = canChange,
                modifier = Modifier.fillMaxWidth().padding(vertical = 12.dp).heightIn(min = 48.dp)) {
                Icon(Icons.Default.Add, null)
                Text(tr("컴퓨터 추가", "Add computer"))
            }
        }
    }
    rename?.let { target ->
        var name by remember(target) { mutableStateOf(target.name) }
        AlertDialog(onDismissRequest = { rename = null }, title = { Text(tr("컴퓨터 이름", "Computer name")) },
            text = { OutlinedTextField(name, { name = it.take(48) }, singleLine = true) },
            confirmButton = { TextButton(onClick = { studio.renameComputer(target.id, name); rename = null }) { Text(tr("저장", "Save")) } },
            dismissButton = { TextButton(onClick = { rename = null }) { Text(tr("취소", "Cancel")) } })
    }
}
