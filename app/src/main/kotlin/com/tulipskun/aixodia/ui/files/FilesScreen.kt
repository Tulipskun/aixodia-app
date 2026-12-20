@file:OptIn(androidx.compose.foundation.ExperimentalFoundationApi::class)

package com.tulipskun.aixodia.ui.files

import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Description
import androidx.compose.material.icons.filled.Folder
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Surface
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.SettingsStore
import com.tulipskun.aixodia.data.remote.ClientToken
import com.tulipskun.aixodia.data.remote.FilesApi
import com.tulipskun.aixodia.data.remote.RemoteDirectory
import com.tulipskun.aixodia.data.remote.RemoteFile
import com.tulipskun.aixodia.data.remote.RoomClient
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import java.text.DateFormat
import java.util.Date
import kotlin.math.ln
import kotlin.math.pow

private enum class FileAction { Rename, Permissions, Delete }

/**
 * What the progress bar under the path is describing. `label` names the file and,
 * for a batch, which one of how many, so a long upload of ten files says which
 * of them the bar belongs to instead of looking like one endless transfer.
 */
private data class Transfer(val label: String, val sent: Long, val total: Long)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FilesScreen(
    settings: SettingsStore,
    room: RoomClient,
    clientToken: ClientToken = ClientToken.shared,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val clip = LocalClipboardManager.current
    val api = remember(settings, context, room, clientToken) {
        FilesApi(settings, context.contentResolver, room, clientToken)
    }
    val scope = rememberCoroutineScope()
    var path by rememberSaveable { mutableStateOf("/") }
    var pathInput by rememberSaveable { mutableStateOf("/") }
    var listing by remember { mutableStateOf<RemoteDirectory?>(null) }
    var loading by remember { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var listError by remember { mutableStateOf("") }
    var actionError by remember { mutableStateOf("") }
    var transfer by remember { mutableStateOf<Transfer?>(null) }
    var newFolder by remember { mutableStateOf(false) }
    var folderName by remember { mutableStateOf("") }
    var selected by remember { mutableStateOf<RemoteFile?>(null) }
    var action by remember { mutableStateOf<FileAction?>(null) }
    var editName by remember { mutableStateOf("") }
    var mode by remember { mutableStateOf("0644") }
    var pendingDownload by remember { mutableStateOf<RemoteFile?>(null) }
    var sortKey by rememberSaveable { mutableStateOf(FileSortKey.Name.value) }
    var sortDesc by rememberSaveable { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    var selection by remember { mutableStateOf<Set<String>>(emptySet()) }
    var preview by remember { mutableStateOf<RemoteFile?>(null) }
    var confirmDeleteSelection by remember { mutableStateOf(false) }
    var openWithTarget by remember { mutableStateOf<RemoteFile?>(null) }
    val sort = FileSort(FileSortKey.from(sortKey), sortDesc)
    val ordered = remember(listing?.entries, sort) { sortedEntries(listing?.entries.orEmpty(), sort) }

    fun load(target: String) {
        selection = emptySet()
        path = target
        pathInput = target
        loading = true
        listError = ""
        scope.launch {
            runCatching { api.list(target) }
                .onSuccess {
                    listing = it
                    path = it.path
                    pathInput = it.path
                    // Remembered only once the engine has agreed the path
                    // exists: a typo that failed to list must not become the
                    // folder the next open lands in.
                    settings.saveFilesPath(it.path)
                }
                .onFailure { listError = it.message ?: "Cannot list folder" }
            loading = false
        }
    }

    // Both choices land in one preference, so a reopened screen cannot show a
    // new column ordered by the old direction.
    fun applySort(key: String? = null, descending: Boolean? = null) {
        key?.let { sortKey = it }
        descending?.let { sortDesc = it }
        val value = FileSort(FileSortKey.from(sortKey), sortDesc).stored()
        scope.launch { settings.saveFilesSort(value) }
    }

    fun copyPaths(text: String, message: String) {
        if (text.isBlank()) return
        clip.setText(AnnotatedString(text))
        Toast.makeText(context, message, Toast.LENGTH_SHORT).show()
    }

    // One trip for the whole selection: the picker hands over every file that
    // was ticked, and uploadBatch puts them up one after another, naming each
    // failure instead of stopping at it.
    val uploadPicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) {
            val target = path
            busy = true
            transfer = Transfer("", 0L, -1L)
            scope.launch {
                val items = uris.map { it to api.displayName(it) }
                val failures = uploadBatch(
                    items = items,
                    onProgress = { label, sent, total -> transfer = Transfer(label, sent, total) },
                    upload = { uri, name, report -> api.upload(uri, target, name, onProgress = report) },
                )
                busy = false
                transfer = null
                if (failures.isNotEmpty()) actionError = failures.joinToString("\n")
                load(target)
            }
        }
    }
    fun openInSystem(uri: Uri, name: String) {
        val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extensionOf(name))
            ?: "application/octet-stream"
        val intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, mime)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        runCatching { context.startActivity(Intent.createChooser(intent, "Open with")) }
            .onFailure { actionError = "No app can open $name" }
    }

    val downloadPicker = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
        val file = pendingDownload
        val wanted = openWithTarget != null
        if (uri != null && file != null) {
            busy = true
            transfer = Transfer(file.name, 0L, -1L)
            scope.launch {
                runCatching {
                    api.download(file.path, uri) { done, total -> transfer = Transfer(file.name, done, total) }
                }
                    .onFailure { actionError = it.message ?: "Download failed" }
                    .onSuccess { if (wanted) openInSystem(uri, file.name) }
                busy = false
                transfer = null
                pendingDownload = null
                openWithTarget = null
            }
        } else {
            pendingDownload = null
            openWithTarget = null
        }
    }

    // A folder picker lets one selection of files be saved in one trip, each with
    // its own name. A failure is reported and the next file in the selection
    // still gets written, the same promise the upload batch makes.
    val downloadTreePicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { tree ->
        val files = ordered.filter { it.path in selection }
        if (tree != null && files.isNotEmpty()) {
            busy = true
            scope.launch {
                val failures = mutableListOf<String>()
                files.forEach { file ->
                    runCatching {
                        val mime = MimeTypeMap.getSingleton()
                            .getMimeTypeFromExtension(extensionOf(file.name))
                            ?: "application/octet-stream"
                        val target = DocumentsContract.createDocument(
                            context.contentResolver,
                            tree,
                            mime,
                            file.name,
                        ) ?: throw IllegalStateException("cannot create file")
                        api.download(file.path, target)
                    }.onFailure { failures += file.name + ": " + (it.message ?: "download failed") }
                }
                busy = false
                if (failures.isNotEmpty()) actionError = failures.joinToString("\n")
                selection = emptySet()
            }
        }
    }

    // Back leaves the file manager for the app it was opened from. Walking up
    // the tree is what the parent-folder arrow in the header is for; a reader
    // who presses back in a deep folder wants the chat, not the folder above.
    BackHandler(onBack = onBack)
    LaunchedEffect(Unit) {
        val saved = FileSort.parse(settings.filesSortFlow.first())
        sortKey = saved.key.value
        sortDesc = saved.descending
        load(settings.filesPathFlow.first())
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Text(
                        if (selection.isEmpty()) "Files" else "${selection.size} selected",
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
                    }
                },
                actions = {
                    if (selection.isNotEmpty()) {
                        IconButton(onClick = {
                            copyPaths(pathsToCopy(ordered, selection), context.getString(R.string.copied))
                        }) {
                            Icon(Icons.Default.ContentCopy, contentDescription = "Copy paths")
                        }
                        IconButton(onClick = { selection = emptySet() }) {
                            Icon(Icons.Default.Close, contentDescription = "Clear selection")
                        }
                    }
                    // One overflow keeps the bar from overflowing when a selection
                    // adds its own actions; the common ones stay one tap away.
                    Box {
                        IconButton(onClick = { menu = true }) {
                            Icon(Icons.Default.MoreVert, contentDescription = "More actions")
                        }
                        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                            DropdownMenuItem(
                                text = { Text("Refresh") },
                                onClick = { menu = false; load(path) },
                            )
                            DropdownMenuItem(
                                text = { Text("New folder") },
                                onClick = { menu = false; folderName = ""; newFolder = true },
                            )
                            DropdownMenuItem(
                                text = { Text("Upload files") },
                                onClick = { menu = false; uploadPicker.launch(arrayOf("*/*")) },
                            )
                            if (selection.isEmpty()) {
                                DropdownMenuItem(
                                    text = { Text("Select all") },
                                    onClick = {
                                        menu = false
                                        selection = ordered.map { it.path }.toSet()
                                    },
                                )
                            } else {
                                DropdownMenuItem(
                                    text = { Text("Download selected") },
                                    onClick = { menu = false; downloadTreePicker.launch(null) },
                                )
                                DropdownMenuItem(
                                    text = { Text("Delete selected") },
                                    onClick = { menu = false; confirmDeleteSelection = true },
                                )
                            }
                            for (option in FileSortKey.entries) {
                                DropdownMenuItem(
                                    text = { Text((if (option.value == sortKey) "✓ " else "") + option.label) },
                                    onClick = { applySort(key = option.value); menu = false },
                                )
                            }
                            DropdownMenuItem(
                                text = { Text(if (sortDesc) "Descending" else "Ascending") },
                                onClick = { applySort(descending = !sortDesc); menu = false },
                            )
                        }
                    }
                },
            )
        },
    ) { padding ->
        Column(
            Modifier.fillMaxSize().padding(padding).padding(horizontal = 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            OutlinedTextField(
                value = pathInput,
                onValueChange = { pathInput = it },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                label = { Text("Linux path") },
                trailingIcon = {
                    TextButton(onClick = { load(pathInput) }, enabled = !busy) { Text("Go") }
                },
            )
            Row(verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = { listing?.parent?.let(::load) }, enabled = listing?.parent != null && !busy) {
                    Icon(Icons.Default.ArrowUpward, contentDescription = "Parent folder")
                }
                Text(
                    listing?.path ?: path,
                    modifier = Modifier.weight(1f),
                    style = MaterialTheme.typography.bodySmall,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text((listing?.entries?.size ?: 0).toString() + " items", style = MaterialTheme.typography.labelSmall)
            }
            if (busy) {
                val value = transfer
                if (value != null && value.label.isNotBlank()) {
                    Text(
                        value.label,
                        style = MaterialTheme.typography.labelSmall,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                if (value != null && value.total > 0L) {
                    LinearProgressIndicator(
                        progress = { (value.sent.toFloat() / value.total).coerceIn(0f, 1f) },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Text(humanSize(value.sent) + " / " + humanSize(value.total), style = MaterialTheme.typography.labelSmall)
                } else {
                    LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
                    Text("Transferring…", style = MaterialTheme.typography.labelSmall)
                }
            }
            if (listError.isNotBlank()) {
                Surface(
                    color = MaterialTheme.colorScheme.errorContainer,
                    contentColor = MaterialTheme.colorScheme.onErrorContainer,
                    shape = RoundedCornerShape(10.dp),
                    modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(start = 12.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(listError, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
                        TextButton(onClick = { load(path) }) { Text("Retry") }
                    }
                }
            }
            if (actionError.isNotBlank()) {
                Surface(
                    color = MaterialTheme.colorScheme.errorContainer,
                    contentColor = MaterialTheme.colorScheme.onErrorContainer,
                    shape = RoundedCornerShape(10.dp),
                    modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(start = 12.dp, end = 4.dp, top = 2.dp, bottom = 2.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(actionError, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
                        IconButton(onClick = { actionError = "" }) {
                            Icon(Icons.Default.Close, contentDescription = "Dismiss error")
                        }
                    }
                }
            }
            if (loading) {
                Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator()
                }
            } else if (ordered.isEmpty() && listError.isBlank()) {
                Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                    Column(
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.Center,
                        modifier = Modifier.padding(24.dp),
                    ) {
                        Icon(
                            Icons.Default.Folder,
                            contentDescription = null,
                            tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.6f),
                            modifier = Modifier.size(48.dp),
                        )
                        Spacer(Modifier.height(8.dp))
                        Text(
                            "This folder is empty",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            } else {
                LazyColumn(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    items(ordered, key = { it.path }) { file ->
                        FileRow(
                            file = file,
                            enabled = !busy,
                            isSelected = file.path in selection,
                            onOpen = {
                                if (selection.isNotEmpty()) {
                                    selection = if (file.path in selection) selection - file.path else selection + file.path
                                } else if (file.isDirectory) load(file.path)
                                else preview = file
                            },
                            onSelect = {
                                selection = if (file.path in selection) selection - file.path else selection + file.path
                            },
                            onCopyPath = { copyPaths(file.path, context.getString(R.string.copied)) },
                            onAction = {
                                selected = file
                                editName = file.name
                                mode = file.permissions.ifBlank { "0644" }
                                action = it
                            },
                        )
                    }
                }
            }
        }
    }

    if (newFolder) {
        AlertDialog(
            onDismissRequest = { newFolder = false },
            title = { Text("Create folder") },
            text = {
                OutlinedTextField(value = folderName, onValueChange = { folderName = it }, singleLine = true, label = { Text("Folder name") })
            },
            confirmButton = {
                TextButton(onClick = {
                    val target = path.trimEnd('/') + "/" + folderName.trim()
                    busy = true
                    scope.launch {
                        runCatching { api.mkdir(target) }.onFailure { actionError = it.message ?: "Create failed" }
                        busy = false
                        newFolder = false
                        load(path)
                    }
                }, enabled = folderName.isNotBlank() && !busy) { Text("Create") }
            },
            dismissButton = { TextButton(onClick = { newFolder = false }) { Text("Cancel") } },
        )
    }

    val file = selected
    when (action) {
        FileAction.Rename -> if (file != null) AlertDialog(
            onDismissRequest = { action = null },
            title = { Text("Rename") },
            text = { OutlinedTextField(value = editName, onValueChange = { editName = it }, singleLine = true) },
            confirmButton = {
                TextButton(onClick = {
                    val target = file.path.substringBeforeLast('/') + "/" + editName.trim()
                    busy = true
                    scope.launch {
                        runCatching { api.rename(file.path, target) }.onFailure { actionError = it.message ?: "Rename failed" }
                        busy = false
                        action = null
                        selected = null
                        load(path)
                    }
                }, enabled = editName.isNotBlank() && editName != file.name && !busy) { Text("Rename") }
            },
            dismissButton = { TextButton(onClick = { action = null }) { Text("Cancel") } },
        )
        FileAction.Permissions -> if (file != null) AlertDialog(
            onDismissRequest = { action = null },
            title = { Text("Permissions") },
            text = { OutlinedTextField(value = mode, onValueChange = { mode = it }, singleLine = true, label = { Text("Octal mode, e.g. 0755") }) },
            confirmButton = {
                TextButton(onClick = {
                    busy = true
                    scope.launch {
                        runCatching { api.chmod(file.path, mode) }.onFailure { actionError = it.message ?: "chmod failed" }
                        busy = false
                        action = null
                        selected = null
                        load(path)
                    }
                }, enabled = mode.matches(Regex("0?[0-7]{3,4}")) && !busy) { Text("Apply") }
            },
            dismissButton = { TextButton(onClick = { action = null }) { Text("Cancel") } },
        )
        FileAction.Delete -> if (file != null) AlertDialog(
            onDismissRequest = { action = null },
            title = { Text("Delete " + file.name + "?") },
            text = { Text(if (file.isDirectory) "The folder and all its contents will be deleted." else "This file will be permanently deleted.") },
            confirmButton = {
                TextButton(onClick = {
                    busy = true
                    scope.launch {
                        runCatching { api.delete(file.path, recursive = file.isDirectory) }
                            .onFailure { actionError = it.message ?: "Delete failed" }
                        busy = false
                        action = null
                        selected = null
                        load(path)
                    }
                }, enabled = !busy) { Text("Delete", color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton(onClick = { action = null }) { Text("Cancel") } },
        )
        null -> Unit
    }

    if (confirmDeleteSelection) {
        AlertDialog(
            onDismissRequest = { confirmDeleteSelection = false },
            title = { Text("Delete ${selection.size} item(s)?") },
            text = { Text("The selected files and folders will be permanently deleted.") },
            confirmButton = {
                TextButton(onClick = {
                    val targets = ordered.filter { it.path in selection }
                    busy = true
                    scope.launch {
                        val failures = mutableListOf<String>()
                        targets.forEach { target ->
                            runCatching { api.delete(target.path, recursive = target.isDirectory) }
                                .onFailure { failures += target.name + ": " + (it.message ?: "delete failed") }
                        }
                        busy = false
                        confirmDeleteSelection = false
                        if (failures.isNotEmpty()) actionError = failures.joinToString("\n")
                        load(path)
                    }
                }, enabled = !busy) {
                    Text("Delete", color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = { TextButton(onClick = { confirmDeleteSelection = false }) { Text("Cancel") } },
        )
    }

    val shown = preview
    if (shown != null) {
        FileViewer(
            file = shown,
            api = api,
            onBack = { preview = null },
            onDownload = {
                pendingDownload = shown
                downloadPicker.launch(shown.name)
            },
            onOpenWith = {
                pendingDownload = shown
                openWithTarget = shown
                downloadPicker.launch(shown.name)
            },
            onCopyPath = { copyPaths(shown.path, context.getString(R.string.copied)) },
        )
    }
}

@Composable
private fun FileRow(
    file: RemoteFile,
    enabled: Boolean,
    isSelected: Boolean,
    onOpen: () -> Unit,
    onSelect: () -> Unit,
    onCopyPath: () -> Unit,
    onAction: (FileAction) -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(if (isSelected) MaterialTheme.colorScheme.secondaryContainer else MaterialTheme.colorScheme.background)
            .combinedClickable(enabled = enabled, onClick = onOpen, onLongClick = onSelect)
            .semantics { selected = isSelected }
            .padding(vertical = 9.dp, horizontal = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Icon(
            if (isSelected) Icons.Default.CheckCircle
            else if (file.isDirectory) Icons.Default.Folder
            else Icons.Default.Description,
            contentDescription = null,
            tint = if (isSelected || file.isDirectory) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.size(24.dp),
        )
        Column(Modifier.weight(1f)) {
            Text(file.name, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyMedium)
            val detail = buildList {
                if (!file.isDirectory) add(humanSize(file.size))
                if (file.permissions.isNotBlank()) add(file.permissions)
                if (file.uid >= 0 && file.gid >= 0) add(file.uid.toString() + ":" + file.gid)
                if (file.modified > 0) add(DateFormat.getDateTimeInstance().format(Date(file.modified * 1000)))
            }.joinToString(" · ")
            Text(detail, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        Box {
            IconButton(onClick = { menu = true }, enabled = enabled) {
                Icon(Icons.Default.MoreVert, contentDescription = "File actions")
            }
            DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                DropdownMenuItem(text = { Text("Copy path") }, onClick = { menu = false; onCopyPath() })
                DropdownMenuItem(text = { Text("Rename") }, onClick = { menu = false; onAction(FileAction.Rename) })
                DropdownMenuItem(text = { Text("Permissions") }, onClick = { menu = false; onAction(FileAction.Permissions) })
                DropdownMenuItem(text = { Text("Delete") }, onClick = { menu = false; onAction(FileAction.Delete) })
            }
        }
    }
}

internal fun humanSize(bytes: Long): String {
    if (bytes < 1024) return bytes.toString() + " B"
    val units = listOf("KB", "MB", "GB", "TB")
    val exponent = (ln(bytes.toDouble()) / ln(1024.0)).toInt().coerceIn(1, units.size)
    return String.format("%.1f %s", bytes / 1024.0.pow(exponent), units[exponent - 1])
}
