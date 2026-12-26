package one.calypsocloud.ezharness

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class GuardTest {
    @Test
    fun `what could give the agent more rights is off limits`() {
        for (app in listOf(
            BuildConfig.APPLICATION_ID, "com.android.permissioncontroller", "com.google.android.permissioncontroller",
            "com.google.android.packageinstaller", "com.samsung.android.packageinstaller",
        )) assertTrue(app, Guard.offLimits(app))
        assertFalse(Guard.offLimits("com.google.android.apps.maps"))
        assertTrue(Guard.onlyForNow("com.android.settings"))
    }

    @Test
    fun `final steps are recognised`() {
        for (s in listOf("Send", "SEND", "Send message", "Pay RM 12.00", "Buy now", "Place order", "Delete", "Hantar", "Sahkan", "Install", "Update", "Pasang", "Kemas kini", "Send · 3 photos")) assertTrue(s, Guard.isFinal(s))
        for (s in listOf("", "Sender", "Payments", "Postcode", "Search", "Settings", "Recall", "Next", "Installed", "Updates available", "I'll send you the notes tomorrow morning, if the train is on time again")) assertFalse(s, Guard.isFinal(s))
    }

    @Test
    fun `an icon goes by its name inside the app`() {
        assertEquals("btn send message", Guard.words("com.example:id/btnSend_message"))
        assertTrue(Guard.isFinal(Guard.words("com.example:id/send_button")))
        assertFalse(Guard.isFinal(Guard.words("com.example:id/sender_name")))
        assertEquals("", Guard.words(""))
    }

    @Test
    fun `enter asks, except in a search field`() {
        assertFalse(Guard.enterSends("com.android.chrome:id/url_bar", null))
        assertFalse(Guard.enterSends(null, "Search here"))
        assertTrue(Guard.enterSends("com.example:id/entry", "Message"))
        assertTrue(Guard.enterSends(null, null))
    }

    @Test
    fun `only web addresses open`() {
        assertTrue(Guard.link("https://example.com/a?b=c"))
        for (s in listOf("tel:123", "intent://x#Intent;end", "file:///sdcard/x", "javascript:alert(1)", "https://", "market://details?id=x", " https://example.com")) assertFalse(s, Guard.link(s))
    }

    @Test
    fun `settings never get a lasting yes, nor does their search`() {
        for (app in listOf("com.android.settings", "com.android.vending", "com.android.settings.intelligence", "com.google.android.settings.intelligence")) {
            assertEquals(app, Access.Ask, Guard.access(app, Access.Always))
            assertEquals(app, Access.Never, Guard.access(app, Access.Never))
        }
        assertEquals(Access.Always, Guard.access("com.example.notes", Access.Always))
        assertEquals(Access.Ask, Guard.access("com.example.notes", null))
    }

    @Test
    fun `a finger can answer, the agent can't`() {
        assertFalse("a finger while the service runs", Guard.madeByService(0x800, 4))
        assertFalse("a finger on Android 16", Guard.madeByService(0, 4))
        assertTrue("a made touch", Guard.madeByService(0x800, -1))
        assertTrue("a made touch on Android 11", Guard.madeByService(0x802, 0))
    }

    @Test
    fun `places in a picture lead back to the screen`() {
        val z = Zoom.of(0, 100, 1080, 2400)
        assertEquals(576 to 1280, z.width to z.height)
        assertEquals(540 to 1300, z.real(288, 640)?.let { (x, y) -> x to y })
        for ((x, y) in listOf(0 to 0, 575 to 1279)) z.real(x, y)!!.let { (a, b) -> assertTrue("$a,$b", a in 0 until 1080 && b in 100 until 2500) }
        for ((x, y) in listOf(576 to 0, 0 to 1280, -1 to 5)) assertNull(z.real(x, y))
        assertEquals(7 to 9, Zoom.of(0, 0, 300, 200).real(7, 9))
    }

    @Test
    fun `codes and addresses can be typed loosely`() {
        assertEquals("ABCDEFGH2345", Guard.code("abcd-efgh 2345"))
        assertEquals("192.168.1.20" to 47821, Guard.address(" 192.168.1.20 "))
        assertEquals("my-pc" to 99, Guard.address("my-pc:99"))
        assertEquals("fd00::1" to 47821, Guard.address("fd00::1"))
        assertEquals("fd00::1" to 99, Guard.address("[fd00::1]:99"))
        for (s in listOf("", "x:y", "http://x", "x:70000")) assertNull(s, Guard.address(s))
    }

    @Test
    fun `passwords never show`() {
        assertEquals("[3] field \"Password\", a password (hidden), in use", Seen("field", "Password", value = "hunter2", focused = true, secret = true).line(3))
        assertEquals("[1] switch \"Wi-Fi\", on", Seen("switch", "Wi-Fi", on = true).line(1))
        assertEquals("[2] field \"To\" = \"a b\"", Seen("field", "To", value = "a\n  b").line(2))
    }

    /** The same numbers as in plugins/test.py, so both ends agree. */
    @Test
    fun `the proof matches the plugin's`() {
        assertEquals("564d7f88d822952862e202834b116b799d5e8726579af1b8136044b3dd171255", Link.proof("ABCDEFGHJKMN", "phone", "ab".repeat(32), "cd".repeat(16)))
    }
}
