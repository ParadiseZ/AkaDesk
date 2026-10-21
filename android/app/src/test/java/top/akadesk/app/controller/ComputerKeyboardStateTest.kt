package top.akadesk.app.controller

import org.junit.Assert.*
import org.junit.Test

class ComputerKeyboardStateTest {
    @Test fun modifiersTapIndividuallyAndLatchOnlyInCombinationMode() {
        val normal = ComputerKeyboardState()
        ComputerKeyboardState.modifierKeys.forEach { code ->
            val (state, tap) = normal.select(code)
            assertEquals(normal, state)
            assertEquals(listOf(MappingAction(MappingActionKind.Key, code)), tap!!.effectiveActions())
        }
        var combined = normal.toggleMode()
        ComputerKeyboardState.modifierKeys.forEach { code ->
            val (next, tap) = combined.select(code)
            assertNull(tap)
            combined = next
        }
        val (after, chord) = combined.select(0x43)
        assertEquals(combined, after)
        assertEquals(setOf(0x11,0x10,0x12,0x5b,0x43), chord!!.effectiveActions().map { it.code }.toSet())
        assertTrue(InputKeys.valid(chord))
        combined = combined.select(0x12).first
        assertFalse(combined.select(0x43).second!!.alt)
        val reset = combined.toggleMode()
        assertFalse(reset.combinationMode)
        assertTrue(reset.modifiers.isEmpty())
        assertEquals(listOf(MappingAction(MappingActionKind.Key,0x43)),reset.select(0x43).second!!.effectiveActions())
    }

    @Test fun defaultShortcutsAndNumericKeyboardUseValidWindowsKeys() {
        assertTrue(InputKeys.validProfile(InputKeys.keyboardDefaults()))
        assertTrue(InputKeys.keyboardDefaults().any {it.key==0x5b && !it.meta})
        assertTrue(InputKeys.keyboardDefaults().any {it.ctrl && it.shift && it.key==0x1b})
        (listOf(0x5d,0x90,0x6f,0x6a,0x6d,0x6b,0x6e)+(0x60..0x69)).forEach {code->
            val key=ComputerKeyboardState().select(code).second!!
            assertTrue(InputKeys.valid(key))
            assertEquals(code,key.effectiveActions().single().code)
        }
    }
}
