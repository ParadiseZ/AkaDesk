package top.akadesk.app.ui.home

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.*
import kotlinx.coroutines.launch
import top.akadesk.app.controller.*

internal object KeyboardColors {
    val background = Color(0xFF201F23)
    val header = Color(0xFF333239)
    val key = Color(0xFF3B3D44)
    val text = Color(0xFFD6D5D9)
    val accent = Color(0xFF477FF1)
}

@Composable
internal fun FittedKeyText(text: String, modifier: Modifier = Modifier, maxSize: Int = 18, maxLines: Int = 1, color: Color = KeyboardColors.text) {
    FittedKeyText(AnnotatedString(text), modifier, maxSize, maxLines, color)
}

@Composable
internal fun FittedKeyText(text: AnnotatedString, modifier: Modifier = Modifier, maxSize: Int = 18, maxLines: Int = 1, color: Color = KeyboardColors.text) {
    BasicText(text, modifier, style = TextStyle(color = color, textAlign = TextAlign.Center), maxLines = maxLines,
        autoSize = TextAutoSize.StepBased(minFontSize = 6.sp, maxFontSize = maxSize.sp, stepSize = 1.sp))
}

@Composable
internal fun KeyboardKey(label: String, modifier: Modifier = Modifier, enabled: Boolean = true, selected: Boolean = false,
    description: String = label, onClick: () -> Unit) {
    Box(modifier.clip(RoundedCornerShape(4.dp))
        .background(if (selected) KeyboardColors.accent else KeyboardColors.key)
        .clickable(enabled = enabled, onClick = onClick)
        .semantics { contentDescription = description; this.selected = selected }
        .padding(horizontal = 3.dp, vertical = 2.dp), contentAlignment = Alignment.Center) {
        FittedKeyText(label, maxLines = if ('\n' in label) 2 else 1,
            color = KeyboardColors.text.copy(alpha = if (enabled) 1f else .45f))
    }
}

internal fun keyboardLabel(code: Int): String = when (code) {
    0x08 -> "⬅"; 0x14 -> "Caps"; 0x2c -> "PrtSc"; 0x91 -> "ScrLk"
    0x2d -> "Ins"; 0x2e -> "Del"; 0x21 -> "Page\nUp"; 0x22 -> "Page\nDown"
    0x90 -> "Num"; in 0x60..0x69 -> "${code - 0x60}"
    0x6f -> "/"; 0x6a -> "*"; 0x6d -> "−"; 0x6b -> "+"; 0x6e -> "."
    else -> InputKeys.catalog[code] ?: ""
}

private data class KeySlot(val code: Int, val units: Float = 1f)
private fun slots(vararg codes: Int) = codes.map { KeySlot(it) }

/** Physical main keyboard plus the independent navigation / numeric block. */
@Composable
internal fun MappingKeyboard(modifier: Modifier = Modifier, selected: Set<MappingAction> = emptySet(),
    canSelect: (MappingAction) -> Boolean = { true }, onSelect: (MappingAction) -> Unit) {
    var numeric by rememberSaveable { mutableStateOf(false) }
    val rows = listOf(
        listOf(KeySlot(0x1b), KeySlot(-1, .7f)) + slots(0x70,0x71,0x72,0x73) + KeySlot(-1,.7f) +
            slots(0x74,0x75,0x76,0x77) + KeySlot(-1,.7f) + slots(0x78,0x79,0x7a,0x7b),
        slots(0xc0,0x31,0x32,0x33,0x34,0x35,0x36,0x37,0x38,0x39,0x30,0xbd,0xbb) + KeySlot(0x08,1.8f),
        listOf(KeySlot(0x09,1.5f)) + slots(0x51,0x57,0x45,0x52,0x54,0x59,0x55,0x49,0x4f,0x50,0xdb,0xdd) + KeySlot(0xdc,1.3f),
        listOf(KeySlot(0x14,2f)) + slots(0x41,0x53,0x44,0x46,0x47,0x48,0x4a,0x4b,0x4c,0xba,0xde) + KeySlot(0x0d,1.8f),
        listOf(KeySlot(0x10,2.5f)) + slots(0x5a,0x58,0x43,0x56,0x42,0x4e,0x4d,0xbc,0xbe,0xbf) + KeySlot(0x10,2.3f),
        slots(0x11,0x5b,0x12) + KeySlot(0x20,6f) + slots(0x12,0x5b,0x5d,0x11),
    )
    Row(modifier, horizontalArrangement = Arrangement.spacedBy(14.dp)) {
        Column(Modifier.weight(3.8f).fillMaxHeight(), verticalArrangement = Arrangement.spacedBy(5.dp)) {
            rows.forEachIndexed { rowIndex, row ->
                Row(Modifier.weight(1f).fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    row.forEachIndexed { column, slot ->
                        val keyModifier = Modifier.weight(slot.units).fillMaxHeight()
                        if (slot.code < 0) Spacer(keyModifier)
                        else {
                            val action = MappingAction(MappingActionKind.Key, slot.code)
                            KeyboardKey(keyboardLabel(slot.code), keyModifier.testTag("picker-key-$rowIndex-$column"),
                                canSelect(action), action in selected, action.label(), onClick = { onSelect(action) })
                        }
                    }
                }
            }
        }
        Column(Modifier.weight(1f).fillMaxHeight(), verticalArrangement = Arrangement.spacedBy(5.dp)) {
            Row(Modifier.weight(1f).fillMaxWidth().border(1.dp, Color.Gray, RoundedCornerShape(4.dp))) {
                listOf("控制键", "数字键").forEachIndexed { index, name ->
                    KeyboardKey(name, Modifier.weight(1f).fillMaxHeight(), selected = numeric == (index == 1), onClick = { numeric = index == 1 })
                }
            }
            val sideRows = if (numeric) listOf(slots(0x90,0x6f,0x6a,0x6d), slots(0x67,0x68,0x69,0x6b),
                slots(0x64,0x65,0x66,0x6b), slots(0x61,0x62,0x63,0x0d), listOf(KeySlot(0x60,2f),KeySlot(0x6e),KeySlot(0x0d)))
            else listOf(slots(0x2c,0x91,0x13),slots(0x2d,0x24,0x21),slots(0x2e,0x23,0x22),slots(-1,0x26,-1),slots(0x25,0x28,0x27))
            sideRows.forEach { row ->
                Row(Modifier.weight(1f).fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(5.dp)) {
                    row.forEach { slot ->
                        val keyModifier = Modifier.weight(slot.units).fillMaxHeight()
                        if (slot.code < 0) Spacer(keyModifier) else {
                            val action = MappingAction(MappingActionKind.Key, slot.code)
                            KeyboardKey(keyboardLabel(slot.code), keyModifier, canSelect(action), action in selected, action.label()) { onSelect(action) }
                        }
                    }
                }
            }
        }
    }
}

/** Two compact pages matching the remote keyboard, with a persistent modifier row. */
@Composable
internal fun ComputerKeyboard(enabled: Boolean, onShortcut: (InputShortcut) -> Unit, onRelease: () -> Unit) {
    var state by remember { mutableStateOf(ComputerKeyboardState()) }
    val pager = rememberPagerState { 2 }
    val scope = rememberCoroutineScope()
    LaunchedEffect(enabled) { if (!enabled) state = ComputerKeyboardState() }
    fun select(code: Int) {
        val (next, shortcut) = state.select(code)
        state = next
        shortcut?.let(onShortcut)
    }
    Column(Modifier.fillMaxWidth().testTag("computer-keyboard"), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(Modifier.fillMaxWidth().height(34.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(Modifier.weight(2f).fillMaxHeight().clickable(enabled = enabled) { state = state.toggleMode(); onRelease() }
                .testTag("keyboard-combination-mode"), verticalAlignment = Alignment.CenterVertically) {
                Checkbox(state.combinationMode, onCheckedChange = null, enabled = enabled, modifier = Modifier.size(30.dp))
                FittedKeyText("组合键模式", Modifier.weight(1f), maxSize = 16)
            }
            ComputerKeyboardState.modifierKeys.forEach { code ->
                KeyboardKey(InputKeys.catalog.getValue(code), Modifier.weight(2f).fillMaxHeight().testTag("keyboard-modifier-$code"),
                    enabled, code in state.modifiers, onClick = { select(code) })
            }
        }
        val pages = listOf(
            listOf(slots(0x31,0x32,0x33,0x34,0x35,0x36,0x37,0x38,0x39,0x30),
                slots(0x51,0x57,0x45,0x52,0x54,0x59,0x55,0x49,0x4f,0x50),
                slots(0x41,0x53,0x44,0x46,0x47,0x48,0x4a,0x4b,0x4c,0x08),
                slots(0x5a,0x58,0x43,0x56,0x42,0x4e,0x4d) + listOf(KeySlot(0x20,1.5f),KeySlot(0x0d,1.5f))),
            listOf(slots(0xbd,0xbb,0xdb,0xdd,0xdc,0xba,0xde,0xbc,0xbe,0xbf),
                slots(0x70,0x71,0x72,0x73,0x2c,0x91,0x13,0x1b,0x09,0xc0),
                slots(0x74,0x75,0x76,0x77,0x2d,0x24,0x21,0x14,0x26,-1),
                slots(0x78,0x79,0x7a,0x7b,0x2e,0x23,0x22,0x25,0x28,0x27))
        )
        HorizontalPager(pager, modifier = Modifier.fillMaxWidth().height(150.dp)) { page ->
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        pages[page].forEach { row ->
            Row(Modifier.fillMaxWidth().height(33.dp), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                row.forEach { slot ->
                    val keyModifier = Modifier.weight(slot.units).fillMaxHeight()
                    if (slot.code < 0) Spacer(keyModifier) else {
                        val label = if (page == 1) when (slot.code) {
                            0xbd -> "_ −"; 0xbb -> "+ ="; 0xdb -> "{ ["; 0xdd -> "} ]"; 0xdc -> "| \\"
                            0xba -> ": ;"; 0xde -> "\" '"; 0xbc -> "< ,"; 0xbe -> "> ."; 0xbf -> "? /"
                            0xc0 -> "~ `"; 0x21 -> "PgUp"; 0x22 -> "PgDn"; else -> keyboardLabel(slot.code)
                        } else keyboardLabel(slot.code)
                        KeyboardKey(label, keyModifier.testTag("computer-key-${slot.code}"), enabled,
                            description = InputKeys.catalog.getValue(slot.code), onClick = { select(slot.code) })
                    }
                }
            }
        }
        }
        }
        Row(Modifier.fillMaxWidth().height(22.dp), horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically) {
            repeat(2) { index ->
                Box(Modifier.size(width = 40.dp, height = 22.dp).testTag("keyboard-page-$index")
                    .clickable { scope.launch { pager.animateScrollToPage(index) } }, contentAlignment = Alignment.Center) {
                    Box(Modifier.size(width = 23.dp, height = 4.dp).background(if (pager.currentPage == index) KeyboardColors.text else Color.Gray, RoundedCornerShape(4.dp)))
                }
            }
        }
    }
}
