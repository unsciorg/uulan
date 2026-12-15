package com.uulan.app.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.uulan.app.core.ActiveSessionState
import com.uulan.app.core.SessionEngine
import com.uulan.app.core.UulanNative
import com.uulan.app.model.RemoteDirListing
import com.uulan.app.model.RemoteFileEntry
import kotlinx.coroutines.launch
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import top.yukonga.miuix.kmp.basic.BasicComponent
import top.yukonga.miuix.kmp.basic.ButtonDefaults
import top.yukonga.miuix.kmp.basic.Card
import top.yukonga.miuix.kmp.basic.Icon
import top.yukonga.miuix.kmp.basic.IconButton
import top.yukonga.miuix.kmp.basic.SmallTitle
import top.yukonga.miuix.kmp.basic.Text
import top.yukonga.miuix.kmp.basic.TextButton
import top.yukonga.miuix.kmp.basic.TextField
import top.yukonga.miuix.kmp.icon.MiuixIcons
import top.yukonga.miuix.kmp.icon.symbol.Back
import top.yukonga.miuix.kmp.icon.symbol.Close1
import top.yukonga.miuix.kmp.icon.symbol.Copy
import top.yukonga.miuix.kmp.icon.symbol.Desktop
import top.yukonga.miuix.kmp.icon.symbol.Download
import top.yukonga.miuix.kmp.icon.symbol.File
import top.yukonga.miuix.kmp.icon.symbol.Folder
import top.yukonga.miuix.kmp.icon.symbol.HomeScreen
import top.yukonga.miuix.kmp.icon.symbol.Ok
import top.yukonga.miuix.kmp.icon.symbol.Refresh
import top.yukonga.miuix.kmp.icon.symbol.Send
import top.yukonga.miuix.kmp.preference.SwitchPreference
import top.yukonga.miuix.kmp.preference.WindowDropdownPreference
import top.yukonga.miuix.kmp.symbol.rememberSymbolPainter
import top.yukonga.miuix.kmp.theme.LocalDismissState
import top.yukonga.miuix.kmp.theme.MiuixTheme
import top.yukonga.miuix.kmp.window.WindowBottomSheet

private enum class RemoteSortKey(val label: String) {
    Name("名称"),
    Modified("修改日期"),
    Size("大小"),
}

@Composable
fun RemoteFilesSheet(
    session: ActiveSessionState,
    engine: SessionEngine,
    initialPath: String = "",
    onPathChanged: (String) -> Unit = {},
    onDismiss: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var currentPath by remember { mutableStateOf(initialPath) }
    var pathInput by remember { mutableStateOf(if (initialPath.isEmpty()) "对方电脑" else initialPath) }
    var showHidden by remember { mutableStateOf(false) }
    var sortKey by remember { mutableStateOf(RemoteSortKey.Name) }
    var sortAscending by remember { mutableStateOf(true) }
    var loading by remember { mutableStateOf(true) }
    var listedOnce by remember { mutableStateOf(false) }
    var listing by remember { mutableStateOf(RemoteDirListing()) }
    var selectedPaths by remember { mutableStateOf(emptySet<String>()) }
    var clipboardInput by remember { mutableStateOf("") }

    val filePicker = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.OpenMultipleDocuments(),
    ) { uris ->
        if (uris.isNotEmpty()) {
            engine.sendUris(uris)
            onDismiss()
        }
    }

    fun loadDir(path: String, hidden: Boolean = showHidden) {
        loading = true
        selectedPaths = emptySet()
        scope.launch {
            val res = engine.listRemoteDir(path, hidden)
            if (res.error != null && !listedOnce && path.isNotEmpty()) {
                val fallback = engine.listRemoteDir("", hidden)
                val dir = fallback.dir
                currentPath = dir
                pathInput = if (dir.isEmpty()) "对方电脑" else dir
                onPathChanged(dir)
                listing = fallback
                listedOnce = true
            } else {
                val dir = if (res.error == null) res.dir else path
                currentPath = dir
                pathInput = if (dir.isEmpty()) "对方电脑" else dir
                onPathChanged(dir)
                listing = res
                if (res.error == null) listedOnce = true
            }
            loading = false
        }
    }

    val sortedEntries = remember(listing.entries, currentPath, sortKey, sortAscending) {
        if (currentPath.isEmpty()) {
            listing.entries
        } else {
            val cmp = Comparator<RemoteFileEntry> { a, b ->
                val aFolder = a.isNavigable
                val bFolder = b.isNavigable
                if (aFolder != bFolder) return@Comparator if (aFolder) -1 else 1
                val primary = when (sortKey) {
                    RemoteSortKey.Modified -> a.modifiedMs.compareTo(b.modifiedMs)
                    RemoteSortKey.Size -> a.size.compareTo(b.size)
                    RemoteSortKey.Name -> 0
                }
                val order = if (primary != 0) primary else a.name.compareTo(b.name, ignoreCase = true)
                if (sortAscending) order else -order
            }
            listing.entries.sortedWith(cmp)
        }
    }

    LaunchedEffect(Unit) {
        loadDir(initialPath)
    }

    WindowBottomSheet(
        show = true,
        title = "远程文件 · ${session.info.hostName.ifBlank { session.host }}",
        startAction = {
            val dismiss = LocalDismissState.current
            IconButton(onClick = { dismiss?.invoke() }) {
                Icon(
                    painter = rememberSymbolPainter(MiuixIcons.Symbol.Close1),
                    contentDescription = "关闭",
                    tint = MiuixTheme.colorScheme.onBackground,
                )
            }
        },
        endAction = {
            IconButton(onClick = { loadDir(currentPath) }) {
                Icon(
                    painter = rememberSymbolPainter(MiuixIcons.Symbol.Refresh),
                    contentDescription = "刷新",
                    tint = MiuixTheme.colorScheme.onBackground,
                )
            }
        },
        onDismissRequest = onDismiss,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(bottom = 16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            // Quick send / pull / clipboard actions
            SmallTitle(text = "文件与文本互传")
            Card(modifier = Modifier.fillMaxWidth()) {
                BasicComponent(
                    title = "发送本机文件到被控端",
                    summary = "选择文件后发送至对方的「下载」文件夹",
                    startAction = {
                        Icon(
                            painter = rememberSymbolPainter(MiuixIcons.Symbol.Send),
                            contentDescription = null,
                            tint = MiuixTheme.colorScheme.primary,
                            modifier = Modifier.padding(end = 14.dp).size(22.dp),
                        )
                    },
                    onClick = { filePicker.launch(arrayOf("*/*")) },
                )
                if (session.info.can(UulanNative.CAP_FILE_PULL)) {
                    BasicComponent(
                        title = "接收对方复制的文件",
                        summary = "拉取对方最近 Ctrl+C / ⌘C 复制的文件到${engine.downloadFolderLabel()}",
                        startAction = {
                            Icon(
                                painter = rememberSymbolPainter(MiuixIcons.Symbol.Copy),
                                contentDescription = null,
                                tint = MiuixTheme.colorScheme.primary,
                                modifier = Modifier.padding(end = 14.dp).size(22.dp),
                            )
                        },
                        onClick = {
                            engine.pullRemoteClipboardFiles()
                            onDismiss()
                        },
                    )
                }
            }

            if (session.info.clipboard) {
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    insideMargin = PaddingValues(12.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        TextField(
                            value = clipboardInput,
                            onValueChange = { clipboardInput = it },
                            label = "发送文本到对方剪贴板",
                            useLabelAsPlaceholder = true,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            text = "发送",
                            enabled = clipboardInput.isNotEmpty(),
                            colors = ButtonDefaults.textButtonColorsPrimary(),
                            onClick = {
                                engine.sendClipboardText(clipboardInput)
                                clipboardInput = ""
                            },
                        )
                    }
                }
            }

            SmallTitle(
                text = if (currentPath.isEmpty()) "从对方下载（主目录与磁盘）" else currentPath,
            )

            if (!session.info.fileBrowse) {
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    insideMargin = PaddingValues(14.dp),
                ) {
                    Text(
                        text = "对方的 uulan 版本较旧，不支持浏览文件夹；可在对方电脑上复制文件后使用「接收对方复制的文件」。",
                        fontSize = 13.sp,
                        color = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                    )
                }
            } else {
                Card(modifier = Modifier.fillMaxWidth()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 12.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        IconButton(
                            enabled = listing.parent != null && !loading,
                            onClick = { loadDir(listing.parent ?: "") },
                        ) {
                            Icon(
                                painter = rememberSymbolPainter(MiuixIcons.Symbol.Back),
                                contentDescription = "上一级",
                                tint = MiuixTheme.colorScheme.onBackground,
                            )
                        }
                        TextField(
                            value = pathInput,
                            onValueChange = { pathInput = it },
                            label = "远程路径（回车跳转）",
                            useLabelAsPlaceholder = true,
                            singleLine = true,
                            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Go),
                            keyboardActions = KeyboardActions(
                                onGo = {
                                    val trimmed = pathInput.trim().trim('"')
                                    loadDir(if (trimmed == "对方电脑") "" else trimmed)
                                },
                            ),
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            text = "前往",
                            enabled = !loading,
                            onClick = {
                                val trimmed = pathInput.trim().trim('"')
                                loadDir(if (trimmed == "对方电脑") "" else trimmed)
                            },
                        )
                    }

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 14.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = if (loading) "正在读取…" else "${listing.entries.size} 项 · 已选 ${selectedPaths.size} 项",
                            fontSize = 13.sp,
                            color = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                            modifier = Modifier.weight(1f),
                        )
                        if (selectedPaths.isNotEmpty()) {
                            TextButton(
                                text = "下载 (${selectedPaths.size})",
                                colors = ButtonDefaults.textButtonColorsPrimary(),
                                onClick = {
                                    engine.downloadRemoteFiles(selectedPaths.toList())
                                    onDismiss()
                                },
                            )
                        }
                    }

                    WindowDropdownPreference(
                        title = "排序方式",
                        items = RemoteSortKey.entries.map {
                            if (it == sortKey) "${it.label}（${if (sortAscending) "升序" else "降序"}）" else it.label
                        },
                        selectedIndex = RemoteSortKey.entries.indexOf(sortKey).coerceAtLeast(0),
                        onSelectedIndexChange = { idx ->
                            val picked = RemoteSortKey.entries[idx]
                            if (picked == sortKey) {
                                sortAscending = !sortAscending
                            } else {
                                sortKey = picked
                                sortAscending = picked == RemoteSortKey.Name
                            }
                        },
                    )

                    SwitchPreference(
                        title = "显示隐藏文件",
                        checked = showHidden,
                        onCheckedChange = { next ->
                            showHidden = next
                            loadDir(currentPath, next)
                        },
                    )
                }

                Card(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 180.dp, max = 340.dp),
                ) {
                    if (listing.error != null) {
                        Text(
                            text = listing.error ?: "读取失败",
                            color = MiuixTheme.colorScheme.error,
                            fontSize = 13.sp,
                            modifier = Modifier.padding(16.dp),
                        )
                    } else if (!loading && listing.entries.isEmpty()) {
                        Text(
                            text = "空文件夹",
                            color = MiuixTheme.colorScheme.onSurfaceVariantSummary,
                            fontSize = 13.sp,
                            modifier = Modifier.padding(16.dp),
                        )
                    } else {
                        LazyColumn(modifier = Modifier.fillMaxWidth()) {
                            items(sortedEntries, key = { it.path }) { entry ->
                                val selected = entry.path in selectedPaths
                                RemoteFileRow(
                                    entry = entry,
                                    selected = selected,
                                    onOpen = {
                                        if (entry.isNavigable) {
                                            loadDir(entry.path)
                                        } else {
                                            selectedPaths = if (selected) {
                                                selectedPaths - entry.path
                                            } else {
                                                selectedPaths + entry.path
                                            }
                                        }
                                    },
                                    onToggleSelect = {
                                        if (entry.isDownloadable) {
                                            selectedPaths = if (selected) {
                                                selectedPaths - entry.path
                                            } else {
                                                selectedPaths + entry.path
                                            }
                                        }
                                    },
                                )
                            }
                        }
                    }
                }
            }
            Spacer(Modifier.height(4.dp))
        }
    }
}

@Composable
private fun RemoteFileRow(
    entry: RemoteFileEntry,
    selected: Boolean,
    onOpen: () -> Unit,
    onToggleSelect: () -> Unit,
) {
    val icon = when (entry.kind) {
        "folder" -> MiuixIcons.Symbol.Folder
        "drive" -> MiuixIcons.Symbol.Desktop
        "place" -> MiuixIcons.Symbol.HomeScreen
        else -> MiuixIcons.Symbol.File
    }
    val dateStr = remember(entry.modifiedMs) {
        if (entry.modifiedMs > 0L) {
            SimpleDateFormat("yyyy/MM/dd HH:mm", Locale.getDefault()).format(Date(entry.modifiedMs))
        } else {
            ""
        }
    }
    val summary = when (entry.kind) {
        "file" -> listOfNotNull(dateStr.takeIf { it.isNotEmpty() }, formatBytes(entry.size)).joinToString(" · ")
        "folder" -> if (dateStr.isNotEmpty()) "$dateStr · 文件夹" else "文件夹"
        "drive" -> "磁盘 / 卷"
        "place" -> "常用位置"
        else -> ""
    }
    BasicComponent(
        title = entry.name,
        summary = summary,
        startAction = {
            Icon(
                painter = rememberSymbolPainter(icon),
                contentDescription = null,
                tint = if (entry.isNavigable) MiuixTheme.colorScheme.primary else MiuixTheme.colorScheme.onSurfaceVariantSummary,
                modifier = Modifier.padding(end = 12.dp).size(22.dp),
            )
        },
        endActions = {
            if (entry.isDownloadable) {
                IconButton(onClick = onToggleSelect) {
                    Icon(
                        painter = rememberSymbolPainter(
                            if (selected) MiuixIcons.Symbol.Ok else MiuixIcons.Symbol.Download,
                        ),
                        contentDescription = if (selected) "已选中" else "选择下载",
                        tint = if (selected) MiuixTheme.colorScheme.primary else MiuixTheme.colorScheme.onSurfaceVariantSummary,
                        modifier = Modifier.size(20.dp),
                    )
                }
            }
        },
        onClick = onOpen,
    )
}

private fun formatBytes(bytes: Long): String {
    if (bytes < 1024L) return "$bytes B"
    val kb = bytes / 1024.0
    if (kb < 1024.0) return String.format("%.1f KB", kb)
    val mb = kb / 1024.0
    if (mb < 1024.0) return String.format("%.1f MB", mb)
    return String.format("%.2f GB", mb / 1024.0)
}
