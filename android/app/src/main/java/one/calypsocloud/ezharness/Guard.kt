package one.calypsocloud.ezharness

/** What the user lets the agent do with an app. */
enum class Access { Ask, Always, Never }

/** What the agent may never do, and what always needs a yes. No Android in here, so it's easy to test. */
object Guard {
    /** Apps that could give the agent more rights: granting permissions, installing apps, and this one. */
    fun offLimits(app: String): Boolean =
        app == BuildConfig.APPLICATION_ID || "permissioncontroller" in app || "packageinstaller" in app

    /** Too powerful for a lasting yes: it asks each time the agent starts working. */
    fun onlyForNow(app: String): Boolean = app == "com.android.settings" || app == "com.android.vending" || settingsSearch(app)

    /** The search inside Settings is an app of its own, without a name or an icon. Google's has another package. */
    fun settingsSearch(app: String): Boolean = app.endsWith(".android.settings.intelligence")

    /** What the user chose, except a lasting yes for an app that can't have one. */
    fun access(app: String, chosen: Access?): Access = if (chosen == null || chosen == Access.Always && onlyForNow(app)) Access.Ask else chosen

    private val WORDS = listOf(
        "send", "pay", "buy", "purchase", "order", "checkout", "check out", "transfer", "confirm", "delete", "remove", "erase",
        "install", "update", "uninstall", "post", "publish", "call", "subscribe", "book now", "donate", "reset", "factory", "sign out", "log out",
        "hantar", "bayar", "beli", "padam", "buang", "pindahkan", "sahkan", "panggil", "langgan", "pasang", "kemas kini",
    )
    private val FINAL = Regex("""(?iu)(?<!\p{L})(${WORDS.joinToString("|")})(?!\p{L})""")
    private val SEARCH = Regex("""(?iu)search|query|url|address_?bar|omnibox|find|cari""")

    /**
     * Does a button with this label do something that can't be taken back? Long texts are messages
     * and list rows that happen to have such a word in them, not buttons.
     */
    fun isFinal(label: String): Boolean = label.length <= 60 && FINAL.containsMatchIn(label)

    /** `com.example:id/btnSend_message` as words: what an icon without a label is for. */
    fun words(id: String): String = id.substringAfterLast('/').replace(Regex("(?<=[a-z])(?=[A-Z])"), " ").replace('_', ' ').lowercase().trim()

    /** Enter searches in some fields, and sends in others. */
    fun enterSends(vararg field: CharSequence?): Boolean = field.none { it != null && SEARCH.containsMatchIn(it) }

    /** MotionEvent.FLAG_IS_ACCESSIBILITY_EVENT, which isn't public. */
    private const val FROM_ACCESSIBILITY = 0x800

    /**
     * Did an accessibility service make this touch, and not a finger? The flag isn't enough: up to Android 15,
     * every finger gets it too while a service like this one runs. But a finger is on a touchscreen, whose
     * number is above 0, and a made touch comes from no device.
     */
    fun madeByService(flags: Int, device: Int): Boolean = flags and FROM_ACCESSIBILITY != 0 && device <= 0

    /** A web address, and nothing that could call a number or open a file. */
    fun link(url: String): Boolean = Regex("""(?i)^https?://[^\s/]+\S*$""").matches(url)

    /** The code from the computer, however it was typed. */
    fun code(typed: String): String = typed.uppercase().filter { it in 'A'..'Z' || it in '2'..'9' }

    /** `192.168.1.20`, `my-pc:47821`, `[fd00::1]:47821`: the host and the port. */
    fun address(typed: String): Pair<String, Int>? {
        val t = typed.trim()
        val (host, port) = when {
            t.startsWith("[") -> t.substring(1).substringBefore("]") to t.substringAfter("]").removePrefix(":")
            t.count { it == ':' } > 1 -> t to ""
            else -> t.substringBefore(":") to t.substringAfter(":", "")
        }
        val number = if (port.isEmpty()) Link.PORT else port.toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
        return if (host.isEmpty() || host.any { it.isWhitespace() || it == '/' }) null else host to number
    }
}
