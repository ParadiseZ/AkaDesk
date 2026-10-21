package top.akadesk.app.controller

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

/** Keyboard-panel shortcuts are global and never read or write a mapping profile. */
class KeyboardShortcutStore(context: Context) {
    private val preferences = context.getSharedPreferences("akadesk-keyboard-shortcuts", Context.MODE_PRIVATE)

    fun load(): List<InputShortcut> = runCatching {
        val raw = preferences.getString("shortcuts", null) ?: return InputKeys.keyboardDefaults()
        val array = JSONArray(raw)
        require(array.length() <= 30)
        (0 until array.length()).map { index ->
            val value = array.getJSONObject(index)
            InputShortcut(value.getString("id"), value.getString("label"), value.getInt("key"),
                value.getBoolean("ctrl"), value.getBoolean("alt"), value.getBoolean("shift"), value.getBoolean("meta"))
        }.also { require(valid(it)) }
    }.getOrElse { InputKeys.keyboardDefaults() }

    fun save(values: List<InputShortcut>): Boolean {
        if (!valid(values)) return false
        val array = JSONArray().apply {
            values.forEach { value -> put(JSONObject().put("id", value.id).put("label", value.label).put("key", value.key)
                .put("ctrl", value.ctrl).put("alt", value.alt).put("shift", value.shift).put("meta", value.meta)) }
        }
        return preferences.edit().putString("shortcuts", array.toString()).commit()
    }

    private fun valid(values: List<InputShortcut>) = InputKeys.validProfile(values) && values.all { it.actions.isEmpty() }
}

/** In combination mode modifiers latch locally; each target sends one complete chord. */
data class ComputerKeyboardState(val combinationMode: Boolean = false, val modifiers: Set<Int> = emptySet()) {
    fun toggleMode() = ComputerKeyboardState(!combinationMode)
    fun select(code: Int): Pair<ComputerKeyboardState, InputShortcut?> {
        if (combinationMode && code in modifierKeys) {
            return copy(modifiers = if (code in modifiers) modifiers - code else modifiers + code) to null
        }
        val held = if (combinationMode) modifiers else emptySet()
        return this to InputShortcut("keyboard", InputKeys.catalog.getValue(code), code,
            ctrl = 0x11 in held, alt = 0x12 in held, shift = 0x10 in held, meta = 0x5b in held)
    }

    companion object { val modifierKeys = listOf(0x11, 0x10, 0x12, 0x5b) }
}
