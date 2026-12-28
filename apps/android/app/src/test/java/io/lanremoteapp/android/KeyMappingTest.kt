package io.lanremoteapp.android

import android.view.KeyEvent
import org.junit.Assert.*
import org.junit.Test

class KeyMappingTest {
    @Test fun modifierAndShortcutNamesMatchPublisherTables() {
        assertEquals(RemoteKey(0xffe3, "Control_L"), remoteKey(KeyEvent.KEYCODE_CTRL_LEFT))
        assertEquals(RemoteKey(0xffe9, "Alt_L"), remoteKey(KeyEvent.KEYCODE_ALT_LEFT))
        assertEquals(RemoteKey(0xffeb, "Super_L"), remoteKey(KeyEvent.KEYCODE_META_LEFT))
        assertEquals(RemoteKey(0xffe1, "Shift_L"), remoteKey(modifiers.toMap().getValue("Shift")))
        assertEquals(RemoteKey(0xffff, "Delete"), remoteKey(shortcuts.toMap().getValue("Del")))
        assertEquals(RemoteKey(0xff0d, "Return"), remoteKey(KeyEvent.KEYCODE_ENTER))
        assertEquals(RemoteKey(0xff08, "BackSpace"), remoteKey(KeyEvent.KEYCODE_DEL))
        assertEquals(RemoteKey(0xff51, "Left"), remoteKey(KeyEvent.KEYCODE_DPAD_LEFT))
        assertEquals(RemoteKey(0xffff, "Delete"), remoteKey(KeyEvent.KEYCODE_FORWARD_DEL))
        for ((_, code) in shortcuts + modifiers) assertNotNull(remoteKey(code))
    }

    @Test fun physicalKeysAndSystemActionsStayDistinct() {
        assertEquals(RemoteKey(0x63, "c"), remoteKey(KeyEvent.KEYCODE_C))
        assertEquals(RemoteKey(0xffc9, "F12"), remoteKey(KeyEvent.KEYCODE_F12))
        assertEquals(RemoteKey(0x5c, "backslash"), remoteKey(KeyEvent.KEYCODE_BACKSLASH))
        assertEquals(RemoteKey(0x37, "7"), remoteKey(KeyEvent.KEYCODE_NUMPAD_7))
        assertNull(remoteKey(KeyEvent.KEYCODE_VOLUME_UP))
        assertNull(remoteKey(KeyEvent.KEYCODE_BACK))
        assertNull(remoteKey(KeyEvent.KEYCODE_HOME))
    }
}
