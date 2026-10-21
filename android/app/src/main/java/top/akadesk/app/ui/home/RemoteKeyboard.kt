package top.akadesk.app.ui.home

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Cancel
import androidx.compose.material.icons.outlined.Edit
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.*
import top.akadesk.app.controller.*

@Composable
fun RemoteKeyboard(coordinator: ControllerCoordinator, onClose: () -> Unit) {
    var editing by rememberSaveable { mutableStateOf(false) }
    var initialPage by rememberSaveable { mutableIntStateOf(0) }
    DisposableEffect(coordinator) { onDispose { coordinator.releaseRemoteInput() } }
    if (editing) {
        InputMappingEditor(coordinator, onBack = { editing = false }, keyboardShortcuts = true)
    } else RemoteKeyboardContent(coordinator.remoteInputReady && !coordinator.viewOnly && coordinator.inputForeground,
        coordinator.keyboardShortcuts, coordinator::sendText, coordinator::sendShortcut, coordinator::releaseRemoteInput,
        onClose, onEdit = { coordinator.releaseRemoteInput(); initialPage = 1; editing = true }, initialPage = initialPage)
}

@Composable
internal fun RemoteKeyboardContent(enabled: Boolean, shortcuts: List<InputShortcut>, onText: (String) -> Boolean,
    onShortcut: (InputShortcut) -> Unit, onRelease: () -> Unit, onClose: () -> Unit, onEdit: () -> Unit, initialPage: Int = 0) {
    var page by rememberSaveable { mutableIntStateOf(initialPage) }
    var text by rememberSaveable { mutableStateOf("") }
    var error by remember { mutableStateOf<String?>(null) }
    CompositionLocalProvider(LocalMinimumInteractiveComponentSize provides 30.dp) {
    Column(Modifier.fillMaxWidth().heightIn(max = 290.dp).background(KeyboardColors.background).testTag("remote-keyboard")) {
        Row(Modifier.fillMaxWidth().height(42.dp).background(KeyboardColors.header), verticalAlignment = Alignment.CenterVertically) {
            listOf("输入法", "快捷键", "电脑键盘").forEachIndexed { index, title ->
                Column(Modifier.weight(1f).fillMaxHeight().clickable { page = index; onRelease(); error = null },
                    horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.SpaceBetween) {
                    Spacer(Modifier.height(2.dp))
                    Text(title, fontSize = 18.sp, color = if (page == index) KeyboardColors.accent else KeyboardColors.text)
                    Box(Modifier.width(64.dp).height(2.dp).background(if (page == index) KeyboardColors.accent else KeyboardColors.header))
                }
            }
            IconButton(onClick = { onRelease(); onClose() }, modifier = Modifier.size(42.dp)) {
                Icon(Icons.Outlined.Cancel, "关闭键盘", tint = KeyboardColors.text, modifier = Modifier.size(26.dp))
            }
        }
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 14.dp, vertical = 8.dp)) {
            when (page) {
                0 -> {
                    Row(Modifier.fillMaxWidth().height(38.dp).testTag("keyboard-text-row"),
                        horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                        BasicTextField(text, onValueChange = { text = it; error = null }, singleLine = true,
                            textStyle = TextStyle(color = KeyboardColors.text, fontSize = 15.sp), cursorBrush = SolidColor(KeyboardColors.accent),
                            modifier = Modifier.weight(1f).fillMaxHeight().clip(RoundedCornerShape(4.dp))
                                .background(KeyboardColors.key).testTag("keyboard-text-input"),
                            decorationBox = { input -> Box(Modifier.fillMaxSize().padding(horizontal = 10.dp), contentAlignment = Alignment.CenterStart) {
                                if (text.isEmpty()) Text("输入文字", color = KeyboardColors.text.copy(alpha = .5f), fontSize = 15.sp)
                                input()
                            } })
                        KeyboardKey("发送", Modifier.width(68.dp).fillMaxHeight().testTag("keyboard-send"),
                            enabled = enabled && text.isNotEmpty() && text.toByteArray().size <= 4096 && '\u0000' !in text) {
                            if (onText(text)) { text = ""; error = null } else error = "文字发送失败，请重试"
                        }
                    }
                    if (text.toByteArray().size > 4096) Text("文字过长，请分段发送", color = MaterialTheme.colorScheme.error)
                    error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                }
                1 -> ShortcutKeys(shortcuts, enabled, onShortcut, onEdit)
                2 -> ComputerKeyboard(enabled, onShortcut, onRelease)
            }
        }
    }
    }
}

@Composable
private fun ShortcutKeys(shortcuts: List<InputShortcut>, enabled: Boolean, onShortcut: (InputShortcut) -> Unit, onEdit: () -> Unit) {
    BoxWithConstraints(Modifier.fillMaxWidth().testTag("keyboard-shortcuts")) {
        val columns = if (maxWidth >= 600.dp) 6 else if (maxWidth >= 400.dp) 4 else 3
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            (listOf<InputShortcut?>(null) + shortcuts).chunked(columns).forEach { row ->
                Row(Modifier.fillMaxWidth().height(70.dp), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    row.forEach { shortcut ->
                        if (shortcut == null) Column(Modifier.weight(1f).fillMaxHeight().clickable(onClick = onEdit).testTag("keyboard-edit-shortcuts"),
                            verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally) {
                            Icon(Icons.Outlined.Edit, "编辑映射", tint = KeyboardColors.accent, modifier = Modifier.size(24.dp))
                            Text("编辑映射", color = KeyboardColors.accent, fontSize = 14.sp)
                        } else Column(Modifier.weight(1f).fillMaxHeight().clip(RoundedCornerShape(4.dp))
                            .background(KeyboardColors.header).clickable(enabled = enabled) { onShortcut(shortcut) }
                            .testTag("keyboard-shortcut-${shortcut.id}").padding(8.dp),
                            verticalArrangement = Arrangement.spacedBy(3.dp, Alignment.CenterVertically), horizontalAlignment = Alignment.CenterHorizontally) {
                            FittedKeyText(shortcut.chordLabel().replace(" + ", "+"), Modifier.fillMaxWidth().weight(1f), maxSize = 19,
                                color = KeyboardColors.text.copy(alpha = if (enabled) 1f else .45f))
                            FittedKeyText(shortcut.label, Modifier.fillMaxWidth().weight(1f), maxSize = 18,
                                color = KeyboardColors.text.copy(alpha = if (enabled) 1f else .45f))
                        }
                    }
                    repeat(columns - row.size) { Spacer(Modifier.weight(1f)) }
                }
            }
        }
    }
}
