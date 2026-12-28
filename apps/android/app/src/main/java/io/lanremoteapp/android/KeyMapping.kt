package io.lanremoteapp.android

import android.view.KeyEvent

internal data class RemoteKey(val keysym: Int, val logical: String)

internal val shortcuts = listOf(
    "Esc" to KeyEvent.KEYCODE_ESCAPE,
    "Tab" to KeyEvent.KEYCODE_TAB,
    "Enter" to KeyEvent.KEYCODE_ENTER,
    "Del" to KeyEvent.KEYCODE_FORWARD_DEL,
    "←" to KeyEvent.KEYCODE_DPAD_LEFT,
    "↑" to KeyEvent.KEYCODE_DPAD_UP,
    "↓" to KeyEvent.KEYCODE_DPAD_DOWN,
    "→" to KeyEvent.KEYCODE_DPAD_RIGHT,
    "退格" to KeyEvent.KEYCODE_DEL,
)

internal val modifiers = listOf(
    "Ctrl" to KeyEvent.KEYCODE_CTRL_LEFT,
    "Alt" to KeyEvent.KEYCODE_ALT_LEFT,
    "Meta" to KeyEvent.KEYCODE_META_LEFT,
    "Shift" to KeyEvent.KEYCODE_SHIFT_LEFT,
)

// Physical key identity is independent of Shift. The source receives modifier transitions
// separately. IME strings bypass this table and are delivered only via commit_text.
internal fun remoteKey(code: Int): RemoteKey? = when (code) {
    in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> {
        val letter = 'a' + (code - KeyEvent.KEYCODE_A)
        RemoteKey(letter.code, letter.toString())
    }
    in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> {
        val digit = '0' + (code - KeyEvent.KEYCODE_0)
        RemoteKey(digit.code, digit.toString())
    }
    in KeyEvent.KEYCODE_NUMPAD_0..KeyEvent.KEYCODE_NUMPAD_9 ->
        remoteKey(KeyEvent.KEYCODE_0 + code - KeyEvent.KEYCODE_NUMPAD_0)
    in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> {
        val number = code - KeyEvent.KEYCODE_F1
        RemoteKey(0xffbe + number, "F${number + 1}")
    }
    KeyEvent.KEYCODE_DEL -> RemoteKey(0xff08, "BackSpace")
    KeyEvent.KEYCODE_TAB -> RemoteKey(0xff09, "Tab")
    KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> RemoteKey(0xff0d, "Return")
    KeyEvent.KEYCODE_ESCAPE -> RemoteKey(0xff1b, "Escape")
    KeyEvent.KEYCODE_SPACE -> RemoteKey(0x20, "space")
    KeyEvent.KEYCODE_MOVE_HOME -> RemoteKey(0xff50, "Home")
    KeyEvent.KEYCODE_DPAD_LEFT -> RemoteKey(0xff51, "Left")
    KeyEvent.KEYCODE_DPAD_UP -> RemoteKey(0xff52, "Up")
    KeyEvent.KEYCODE_DPAD_RIGHT -> RemoteKey(0xff53, "Right")
    KeyEvent.KEYCODE_DPAD_DOWN -> RemoteKey(0xff54, "Down")
    KeyEvent.KEYCODE_PAGE_UP -> RemoteKey(0xff55, "Page_Up")
    KeyEvent.KEYCODE_PAGE_DOWN -> RemoteKey(0xff56, "Page_Down")
    KeyEvent.KEYCODE_MOVE_END -> RemoteKey(0xff57, "End")
    KeyEvent.KEYCODE_INSERT -> RemoteKey(0xff63, "Insert")
    KeyEvent.KEYCODE_FORWARD_DEL -> RemoteKey(0xffff, "Delete")
    KeyEvent.KEYCODE_SHIFT_LEFT -> RemoteKey(0xffe1, "Shift_L")
    KeyEvent.KEYCODE_SHIFT_RIGHT -> RemoteKey(0xffe2, "Shift_R")
    KeyEvent.KEYCODE_CTRL_LEFT -> RemoteKey(0xffe3, "Control_L")
    KeyEvent.KEYCODE_CTRL_RIGHT -> RemoteKey(0xffe4, "Control_R")
    KeyEvent.KEYCODE_ALT_LEFT -> RemoteKey(0xffe9, "Alt_L")
    KeyEvent.KEYCODE_ALT_RIGHT -> RemoteKey(0xffea, "Alt_R")
    KeyEvent.KEYCODE_META_LEFT -> RemoteKey(0xffeb, "Super_L")
    KeyEvent.KEYCODE_META_RIGHT -> RemoteKey(0xffec, "Super_R")
    KeyEvent.KEYCODE_SEMICOLON -> RemoteKey(';'.code, "semicolon")
    KeyEvent.KEYCODE_EQUALS -> RemoteKey('='.code, "equal")
    KeyEvent.KEYCODE_COMMA -> RemoteKey(','.code, "comma")
    KeyEvent.KEYCODE_MINUS -> RemoteKey('-'.code, "minus")
    KeyEvent.KEYCODE_PERIOD -> RemoteKey('.'.code, "period")
    KeyEvent.KEYCODE_SLASH -> RemoteKey('/'.code, "slash")
    KeyEvent.KEYCODE_GRAVE -> RemoteKey(96, "grave")
    KeyEvent.KEYCODE_LEFT_BRACKET -> RemoteKey('['.code, "bracketleft")
    KeyEvent.KEYCODE_BACKSLASH -> RemoteKey('\\'.code, "backslash")
    KeyEvent.KEYCODE_RIGHT_BRACKET -> RemoteKey(']'.code, "bracketright")
    KeyEvent.KEYCODE_APOSTROPHE -> RemoteKey('\''.code, "apostrophe")
    else -> null
}
