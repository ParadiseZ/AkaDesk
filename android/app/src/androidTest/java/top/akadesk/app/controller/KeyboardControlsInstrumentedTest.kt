package top.akadesk.app.controller

import android.content.Context
import android.content.pm.ActivityInfo
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import top.akadesk.app.MainActivity
import top.akadesk.app.ui.home.*
import top.akadesk.app.ui.theme.AkaDeskTheme

class KeyboardControlsInstrumentedTest {
    @get:Rule val compose = createAndroidComposeRule<MainActivity>()

    private fun landscape() {
        compose.runOnIdle {
            compose.activity.setTurnScreenOn(true)
            compose.activity.setShowWhenLocked(true)
            compose.activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
        }
        compose.waitUntil(5000) { compose.onRoot().fetchSemanticsNode().boundsInRoot.let {it.width>it.height} }
    }

    @Test fun textRowHasEqualHeightsAndShortcutsShowChordsAndIndependentEditEntry() {
        var sent = ""
        var edited = false
        compose.runOnIdle { compose.activity.setContent { AkaDeskTheme(darkTheme=true) {
            RemoteKeyboardContent(true,InputKeys.keyboardDefaults(),{sent=it;true},{},{},{},{edited=true})
        } } }
        landscape()
        val field = compose.onNodeWithTag("keyboard-text-input").fetchSemanticsNode().boundsInRoot
        val send = compose.onNodeWithTag("keyboard-send").fetchSemanticsNode().boundsInRoot
        assertEquals(field.top,send.top,1f); assertEquals(field.height,send.height,1f)
        compose.onNodeWithText("发送文字").assertDoesNotExist()
        compose.onNodeWithTag("keyboard-text-input").performTextInput("测试文字")
        compose.onNodeWithTag("keyboard-send").performClick()
        compose.runOnIdle {assertEquals("测试文字",sent)}
        compose.onNodeWithText("快捷键",substring=false).performClick()
        compose.onNodeWithText("Ctrl+C",useUnmergedTree=true).assertIsDisplayed()
        compose.onNodeWithText("复制",useUnmergedTree=true).assertIsDisplayed()
        compose.onNodeWithText("默认方案",substring=true).assertDoesNotExist()
        compose.onNodeWithTag("keyboard-edit-shortcuts").performClick()
        compose.runOnIdle {assertTrue(edited)}
    }

    @Test fun computerKeyboardSupportsStandaloneModifiersChordsAndSecondPage() {
        val sent = mutableListOf<InputShortcut>()
        compose.runOnIdle {compose.activity.setContent {AkaDeskTheme(darkTheme=true) {
            RemoteKeyboardContent(true,InputKeys.keyboardDefaults(),{true},sent::add,{},{},{})
        }}}
        landscape()
        compose.onNodeWithText("电脑键盘",substring=false).performClick()
        compose.onNodeWithTag("keyboard-modifier-17").performClick()
        compose.runOnIdle {assertEquals(0x11,sent.single().key);sent.clear()}
        compose.onNodeWithTag("keyboard-combination-mode").performClick()
        compose.onNodeWithTag("keyboard-modifier-17").performClick()
        compose.onNodeWithTag("keyboard-modifier-16").performClick()
        compose.runOnIdle {assertTrue(sent.isEmpty())}
        compose.onNodeWithTag("computer-key-67").performClick()
        compose.runOnIdle {assertTrue(sent.single().ctrl);assertTrue(sent.single().shift);assertEquals(0x43,sent.single().key);sent.clear()}
        compose.onNodeWithTag("keyboard-page-1").performClick()
        compose.onNodeWithTag("computer-key-112").performClick()
        compose.runOnIdle {assertEquals(0x70,sent.single().key);assertTrue(sent.single().ctrl)}
        compose.onNodeWithText("输入法",substring=false).performClick()
        compose.onNodeWithText("电脑键盘",substring=false).performClick()
        compose.onNodeWithTag("computer-key-67").performClick()
        compose.runOnIdle {assertFalse(sent.last().ctrl);assertFalse(sent.last().shift)}
    }

    @Test fun combinationPickerStagesTwoToFourActionsAndClearDoesNotSave() {
        var saved: List<MappingAction>? = null
        compose.runOnIdle {compose.activity.setContent {AkaDeskTheme(darkTheme=true) {
            MappingActionPicker(true,emptyList(),{},{saved=it})
        }}}
        landscape()
        compose.onNodeWithTag("picker-save").assertIsNotEnabled()
        compose.onNodeWithTag("picker-key-5-0").performClick() // Ctrl
        compose.onNodeWithTag("picker-key-3-3").performClick() // D
        compose.onNodeWithTag("picker-save").assertIsEnabled()
        compose.onNodeWithTag("picker-key-3-4").performClick() // F
        compose.onNodeWithTag("picker-key-3-5").performClick() // G
        compose.onNodeWithTag("picker-key-3-6").assertIsNotEnabled()
        compose.runOnIdle {assertNull(saved)}
        compose.onNodeWithTag("picker-save").performClick()
        compose.runOnIdle {assertEquals(4,saved!!.size);assertEquals(0x11,saved!!.first().code);saved=null}
        compose.onNodeWithTag("picker-clear").performClick()
        compose.onNodeWithTag("picker-save").assertIsNotEnabled()
        compose.runOnIdle {assertNull(saved)}
    }

    @Test fun savingGlobalShortcutsNeverChangesMappingProfiles() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val prefs = context.getSharedPreferences("akadesk-keyboard-shortcuts",Context.MODE_PRIVATE)
        val baseline = prefs.all.toMap()
        val profiles = InputProfileStore(context)
        val selected = profiles.selectedProfile()
        val before = profiles.profileNames().associateWith {profiles.exportProfile(it)}
        try {
            val store = KeyboardShortcutStore(context)
            val values = listOf(InputShortcut("test","全局快捷键",0x41,ctrl=true,shift=true))
            assertTrue(store.save(values))
            val c = ControllerCoordinator(context)
            assertEquals(values,c.keyboardShortcuts)
            compose.runOnIdle {compose.activity.setContent {AkaDeskTheme {
                InputMappingEditor(c,{},keyboardShortcuts=true)
            }}}
            compose.onNodeWithText("新方案名称").assertDoesNotExist()
            compose.onNodeWithText("全局快捷键 · Ctrl + Shift + A").performClick()
            compose.onNode(hasSetTextAction() and hasText("名称")).performTextReplacement("更新快捷键")
            compose.onNodeWithText("保存",substring=false).performScrollTo().performClick()
            assertEquals("更新快捷键",KeyboardShortcutStore(context).load().single().label)
            assertEquals(selected,profiles.selectedProfile())
            assertEquals(before,profiles.profileNames().associateWith {profiles.exportProfile(it)})
        } finally {
            val editor = prefs.edit().clear()
            baseline.forEach {(key,value)->if(value is String) editor.putString(key,value)}
            assertTrue(editor.commit())
        }
    }
}
