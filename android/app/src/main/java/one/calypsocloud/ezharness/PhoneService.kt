package one.calypsocloud.ezharness

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.app.KeyguardManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.net.Uri
import android.os.Build
import android.os.BatteryManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Base64
import android.view.Display
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo as Node
import android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction
import android.view.accessibility.AccessibilityWindowInfo
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.io.ByteArrayOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.json.JSONObject

/** A reason the agent can't do something: for the agent, and in a few words for your activity list. */
private class No(message: String, val short: String = message.substringBefore(". ")) : Exception(message)

/** The hands and eyes. Runs while you have it turned on in Android's accessibility settings. */
class PhoneService : AccessibilityService() {
    private val main = Handler(Looper.getMainLooper())
    private lateinit var overlay: Overlay
    private var last: Screen? = null
    @Volatile private var moved = 0L

    /** ezharness has full access, and you let that count here. */
    @Volatile private var free = false

    /** It asked to see what comes next as a picture. */
    private var pictured = false
    private var shot: String? = null
    private var zoom: Zoom? = null

    /** Apps you allowed until the agent is done. */
    private val forNow = mutableSetOf<String>()
    private val done = Runnable { finish() }

    private val awake = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) = Link.poke()
    }

    override fun onServiceConnected() {
        overlay = Overlay(this, ::stopAgent)
        registerReceiver(awake, IntentFilter(Intent.ACTION_USER_PRESENT).apply { addAction(Intent.ACTION_SCREEN_ON) }, RECEIVER_NOT_EXPORTED)
        on = true
        me = this
        Link.start(gone = { overlay.working(null) }, work = ::work)
    }

    override fun onUnbind(intent: Intent?): Boolean {
        on = false
        me = null
        Link.stop()
        overlay.dismiss()
        finish()
        runCatching { unregisterReceiver(awake) }
        return false
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent) {
        moved = SystemClock.uptimeMillis()
    }

    override fun onInterrupt() = Unit

    // ───────────────────────────── one request ─────────────────────────────

    /** On the connection's own thread, one at a time. */
    private fun work(op: String, args: JSONObject, full: Boolean): Answer {
        if (op == "status") return Answer(true, status())
        free = full && Store.followFull
        pictured = args.optBoolean("picture")
        shot = null
        var app = ""
        return try {
            ready()
            if (op != "apps") main.removeCallbacks(done)
            val (what, text) = act(op, args)
            app = if (op == "apps") "" else front()?.let(::name).orEmpty()
            note(app, what, true)
            Answer(true, text, shot)
        } catch (e: No) {
            // What it wanted to open isn't the app that was in front.
            note(if (op.startsWith("open")) "" else app.ifEmpty { front()?.let(::name).orEmpty() }, "${tried(op)}: ${e.short}", false)
            Answer(false, e.message!!)
        } finally {
            // It thinks between steps. After a while without any, it's done.
            main.removeCallbacks(done)
            main.postDelayed(done, 180_000)
        }
    }

    private fun act(op: String, args: JSONObject): Pair<String, String> = when (op) {
        "apps" -> "Listed the apps" to apps(args.optString("search"))
        "screen" -> {
            Thread.sleep(args.optLong("wait", 0).coerceIn(0, 20) * 1000)
            "Read the screen" to look()
        }
        "look" -> {
            Thread.sleep(args.optLong("wait", 0).coerceIn(0, 20) * 1000)
            "Looked at the screen" to photo()
        }
        "swipe" -> swipe(args)
        "open_app" -> open(args.getString("app"))
        "open_link" -> link(args.getString("url"))
        "tap" -> tap(args)
        "type" -> type(args)
        "scroll" -> scroll(args)
        "press" -> press(args.getString("button"))
        else -> throw No("this app doesn't know `$op`. It may need an update")
    }

    private fun tried(op: String) = when (op) {
        "tap" -> "Couldn't tap"
        "swipe" -> "Couldn't swipe"
        "look" -> "Couldn't look at the screen"
        "type" -> "Couldn't type"
        "open_app", "open_link" -> "Couldn't open"
        "scroll" -> "Couldn't scroll"
        "press" -> "Couldn't press a button"
        "apps" -> "Couldn't list the apps"
        else -> "Couldn't read the screen"
    }

    private fun note(app: String, what: String, ok: Boolean) = main.post { Store.did(app, what, ok) }

    /** Before anything: not stopped, awake and unlocked. */
    private fun ready() {
        if (Store.paused) throw No(STOPPED, "you pressed Stop")
        if (!getSystemService(PowerManager::class.java).isInteractive) throw No("the phone's screen is off. Ask the user to unlock it", "the screen was off")
        if (getSystemService(KeyguardManager::class.java).isKeyguardLocked) throw No("the phone is locked. Ask the user to unlock it", "the phone was locked")
    }

    private fun status(): String {
        val battery = getSystemService(BatteryManager::class.java).getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
        val state = try {
            ready()
            "awake and unlocked"
        } catch (e: No) {
            e.message
        }
        return "connected, $state; battery $battery%"
    }

    /** Stop: nothing happens any more until you allow it again. */
    fun stopAgent() {
        Store.pause(true)
        overlay.dismiss()
        finish()
    }

    /** The agent is done, or was stopped. What you allowed for now ends too. */
    private fun finish() {
        main.removeCallbacks(done)
        synchronized(forNow) { forNow.clear() }
        overlay.working(null)
    }

    // ───────────────────────────── permission ─────────────────────────────

    private val homes by lazy {
        packageManager.queryIntentActivities(Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME), 0).map { it.activityInfo.packageName }.filter { it != "com.android.settings" }.toSet()
    }

    private fun name(app: String): String = when (app) {
        in homes -> "Home screen"
        else -> label(this, app)
    }

    /** May the agent use this app? Asks you if you haven't said. */
    private fun enter(app: String) {
        val name = name(app)
        if (Guard.offLimits(app)) throw No("$name is off limits: only the user can use it. Ask them to do that part", "$name is off limits")
        if (app !in homes) when (Guard.access(app, Store.access[app])) {
            Access.Never -> throw No("the user doesn't let you use $name. Don't look for a way around it", "$name is set to Never")
            Access.Always -> Unit
            Access.Ask -> if (!free && synchronized(forNow) { app !in forNow }) {
                val now = Guard.onlyForNow(app)
                val choices = if (now) listOf("Allow this time", "Don't allow") else listOf("Allow this time", "Always allow", "Don't allow")
                val picked = overlay.ask("Let it use $name?", "It can then see, tap and type there. You can change this under Apps.", choices)
                ready()
                when (choices.getOrNull(picked)) {
                    "Allow this time" -> synchronized(forNow) { forNow += app }
                    "Always allow" -> main.post { Store.allow(app, Access.Always) }.also { synchronized(forNow) { forNow += app } }
                    null -> throw No("nobody answered whether you may use $name. Ask the user in your chat first", "you didn't answer about $name")
                    else -> throw No("the user didn't let you use $name. Don't look for a way around it", "you said no to $name")
                }
            }
        }
        overlay.working(if (app in homes) "your phone" else name)
    }

    /** Before what can't be taken back. */
    private fun sure(what: String, app: String) {
        if (!Store.askFinal || free) return
        val picked = overlay.ask(what, "In ${name(app)}. You may not be able to undo it.", listOf("Yes, do it", "No"))
        ready()
        if (picked == -1) throw No("nobody answered, so it wasn't done. Ask the user in your chat first", "you didn't answer")
        if (picked != 0) throw No("the user said no to this. Ask them what they'd like instead", "you said no")
        // While you were asked, the screen may have changed.
        if (front() != app) throw No("another app came to the front meanwhile, so it wasn't done. Read the screen")
    }

    // ───────────────────────────── eyes ─────────────────────────────

    private fun root(): Node? {
        rootInActiveWindow?.takeIf { it.packageName != packageName || isOurs(it) }?.let { return it }
        return windows.firstOrNull { it.type == AccessibilityWindowInfo.TYPE_APPLICATION && it.isActive }?.root
    }

    /** This app's own screen, and not a question of it on top of another app. */
    private fun isOurs(n: Node) = n.window?.type == AccessibilityWindowInfo.TYPE_APPLICATION

    private fun front(): String? = root()?.packageName?.toString()

    /** Wait until the screen stops changing, but not forever: some never do. */
    private fun settle(opening: String? = null) {
        val from = SystemClock.uptimeMillis()
        // A new app takes a while to come to the front.
        while (opening != null && SystemClock.uptimeMillis() - from < 6_000 && front() != opening) Thread.sleep(100)
        Thread.sleep(350)
        while (SystemClock.uptimeMillis() - from < 4_000 && SystemClock.uptimeMillis() - moved < 350) Thread.sleep(60)
    }

    private fun look(): String {
        ready()
        last = null
        val app = front() ?: throw No("the screen can't be read. If it's still loading, wait a moment and read it again. If Android asks a permission, only the user can answer it: ask them")
        enter(app)
        // After a question, look again: it's what is there now that counts.
        val root = root() ?: throw No("the screen changed. Try again")
        if (root.packageName?.toString() != app) return look()
        val screen = Screen.read(root, app)
        last = screen
        zoom = null
        val size = Rect().also(root::getBoundsInScreen)
        val keyboard = if (windows.any { it.type == AccessibilityWindowInfo.TYPE_INPUT_METHOD }) ", keyboard open" else ""
        return "${name(app)} (${size.width()}×${size.height()}$keyboard)\n${screen.text}"
    }

    /** The app in front as a picture, for what has no texts. Only this app: not your notifications, nor the keyboard. */
    private fun photo(): String {
        ready()
        last = null
        val app = front() ?: throw No("the screen can't be seen. If it's still loading, wait a moment and try again. If Android asks a permission, only the user can answer it: ask them")
        enter(app)
        val root = root() ?: throw No("the screen changed. Try again")
        if (root.packageName?.toString() != app) return photo()
        if (hasPassword(root, 0)) throw No("there's a password on the screen, so no picture. Use `screen`: it hides those", "there was a password on it")
        val box = Rect().also { r -> root.window?.getBoundsInScreen(r) ?: root.getBoundsInScreen(r) }
        val full = capture(root, box)
        // While it was taken, something else may have come up, or you pressed Stop.
        ready()
        if (front() != app) throw No("another app came to the front meanwhile. Try again")
        val z = Zoom.of(box.left, box.top, full.width, full.height)
        val small = if (z.scale == 1f) full else Bitmap.createScaledBitmap(full, z.width, z.height, true)
        shot = Base64.encodeToString(ByteArrayOutputStream().also { small.compress(Bitmap.CompressFormat.JPEG, 75, it) }.toByteArray(), Base64.NO_WRAP)
        zoom = z
        last = Screen(app, emptyList(), "")
        return "${name(app)}, as a picture of ${z.width}×${z.height}. Tap and swipe by x and y in it"
    }

    private fun hasPassword(n: Node, depth: Int): Boolean =
        depth <= 60 && n.isVisibleToUser && (n.isPassword && !n.isShowingHintText && !n.text.isNullOrEmpty() || (0 until n.childCount).any { i -> n.getChild(i)?.let { hasPassword(it, depth + 1) } == true })

    private fun capture(root: Node, box: Rect): Bitmap {
        if (Build.VERSION.SDK_INT >= 34) {
            val b = shoot { takeScreenshotOfWindow(root.windowId, mainExecutor, it) }
            if (b.width == box.width() && b.height == box.height()) return b
        }
        val all = overlay.hidden { shoot { takeScreenshot(Display.DEFAULT_DISPLAY, mainExecutor, it) } }
        if (!box.intersect(0, 0, all.width, all.height)) throw No("the screen changed. Try again")
        val out = Bitmap.createBitmap(box.width(), box.height(), Bitmap.Config.ARGB_8888)
        val canvas = Canvas(out)
        canvas.drawBitmap(all, -box.left.toFloat(), -box.top.toFloat(), null)
        // What's on top belongs to others: the clock and icons, a notification, the keyboard.
        val layer = root.window?.layer ?: 0
        for (w in windows) if (w.layer > layer && w.root?.packageName != packageName) {
            canvas.drawRect(Rect().also(w::getBoundsInScreen).apply { offset(-box.left, -box.top) }, Paint())
        }
        return out
    }

    /** Android only allows a few a second. */
    private fun shoot(take: (TakeScreenshotCallback) -> Unit): Bitmap {
        for (attempt in 0 until 8) {
            val done = CountDownLatch(1)
            var got: Bitmap? = null
            var error = 0
            take(object : TakeScreenshotCallback {
                override fun onSuccess(s: ScreenshotResult) {
                    got = s.hardwareBuffer.use { b -> Bitmap.wrapHardwareBuffer(b, s.colorSpace)?.copy(Bitmap.Config.ARGB_8888, false) }
                    done.countDown()
                }
                override fun onFailure(code: Int) { error = code; done.countDown() }
            })
            if (!done.await(5, TimeUnit.SECONDS)) break
            got?.let { return it }
            if (error == ERROR_TAKE_SCREENSHOT_SECURE_WINDOW) throw No("this app doesn't allow pictures of its screen. Use `screen`", "the app doesn't allow it")
            if (error != ERROR_TAKE_SCREENSHOT_INTERVAL_TIME_SHORT) break
            Thread.sleep(200)
        }
        throw No("the phone couldn't take a picture of the screen. Try again, or use `screen`")
    }

    /** What you did worked, even if the screen that came next can't be read. */
    private fun after(what: String, opening: String? = null): Pair<String, String> {
        settle(opening)
        val now = try {
            if (pictured) photo() else look()
        } catch (e: No) {
            "It worked, but you can't see the screen that came next: ${e.message}"
        }
        return what to "$what.\n\n$now"
    }

    /** An element of the screen the agent last saw, if it's still there. */
    private fun element(args: JSONObject): Node? {
        if (!args.has("element") || args.isNull("element")) return null
        val n = args.getInt("element")
        val node = last?.nodes?.getOrNull(n - 1) ?: throw No("there's no element $n. Numbers change with every answer: read the screen again")
        if (!node.refresh() || !node.isVisibleToUser) throw No("element $n isn't on the screen any more. Read it again")
        use(node.packageName?.toString() ?: "")
        return node
    }

    /** An action is only for the app that the agent saw, and that's still in front. */
    private fun use(app: String) {
        val front = front() ?: throw No("the screen can't be read now. Try again")
        if (front != app) throw No("${name(front)} came to the front meanwhile. Read the screen again")
        enter(app)
        if (front() != app) throw No("another app came to the front meanwhile. Read the screen again")
    }

    // ───────────────────────────── hands ─────────────────────────────

    private fun tap(args: JSONObject): Pair<String, String> {
        val hold = args.optBoolean("hold")
        val node = element(args)
        val x: Int
        val y: Int
        val label: String
        val app: String
        var target: Node? = null
        val what = Seen.clean(args.optString("what"), 60)
        if (node != null) {
            val box = Rect().also(node::getBoundsInScreen)
            x = box.centerX()
            y = box.centerY()
            target = generateSequence(node) { it.parent }.take(12).firstOrNull { if (hold) it.isLongClickable else it.isClickable }
            label = Screen.label(node).ifEmpty { target?.let(Screen::label).orEmpty() }.ifEmpty { Guard.words((node.viewIdResourceName ?: target?.viewIdResourceName).orEmpty()) }
            app = node.packageName.toString()
            if (!node.isEnabled) throw No("element ${args.getInt("element")} is disabled")
        } else {
            if (!args.has("x") || !args.has("y")) throw No("say what to tap: an `element`, or `x` and `y`")
            app = last?.app ?: throw No("read the screen first")
            use(app)
            val at = place(args, "x", "y")
            x = at.first
            y = at.second
            label = under(x, y, app, what)
        }
        val short = Seen.clean(label.ifEmpty { what }, 60)
        if (Guard.isFinal(label) || Guard.isFinal(what)) {
            sure("Tap “$short”?", app)
            if (node != null && !(node.refresh() && node.isVisibleToUser)) throw No("it isn't on the screen any more. Read it again")
        }
        val action = if (hold) Node.ACTION_LONG_CLICK else Node.ACTION_CLICK
        if (target?.performAction(action) != true) {
            overlay.aside(x, y) { stroke(x, y, x, y, if (hold) 700 else 60) }
        }
        return after((if (hold) "Held " else "Tapped ") + if (short.isEmpty()) "$x,$y" else "“$short”")
    }

    private fun swipe(args: JSONObject): Pair<String, String> {
        val app = last?.app ?: throw No("read the screen first")
        use(app)
        val (x, y) = place(args, "x", "y")
        val (toX, toY) = place(args, "to_x", "to_y")
        val what = Seen.clean(args.optString("what"), 60)
        val label = under(x, y, app, what)
        // Some buttons are slid, like “Slide to pay”.
        if (Guard.isFinal(label) || Guard.isFinal(what)) sure("Swipe “${Seen.clean(label.ifEmpty { what }, 60)}”?", app)
        overlay.aside(x, y) { stroke(x, y, toX, toY, args.optLong("ms", 300).coerceIn(50, 5_000)) }
        return after("Swiped")
    }

    /** A place on the screen, also when it was said as one in the picture. */
    private fun place(args: JSONObject, x: String, y: String): Pair<Int, Int> {
        val at = args.getInt(x) to args.getInt(y)
        val z = zoom ?: return at
        return z.real(at.first, at.second) ?: throw No("${at.first},${at.second} isn't in the picture, which is ${z.width}×${z.height}")
    }

    /** What a place says it is. In a picture it often says nothing: then the agent has to. */
    private fun under(x: Int, y: Int, app: String, what: String): String {
        val n = root()?.let { at(it, x, y) } ?: throw No("$x,$y isn't on the screen of ${name(app)}")
        val label = Screen.label(n).ifEmpty { n.parent?.takeIf(Screen::useful)?.let(Screen::label).orEmpty() }
        if (zoom != null && label.isEmpty() && what.isEmpty()) throw No("say in `what` what's written or drawn there")
        return label.ifEmpty { what }.ifEmpty { Guard.words((n.viewIdResourceName ?: n.parent?.viewIdResourceName).orEmpty()) }
    }

    /** The smallest element at a place. */
    private fun at(n: Node, x: Int, y: Int): Node? {
        if (!n.isVisibleToUser || !Rect().also(n::getBoundsInScreen).contains(x, y)) return null
        for (i in n.childCount - 1 downTo 0) n.getChild(i)?.let { c -> at(c, x, y)?.let { return it } }
        return n
    }

    private fun type(args: JSONObject): Pair<String, String> {
        val text = args.getString("text")
        val node = element(args) ?: findFocus(Node.FOCUS_INPUT)?.also { use(it.packageName.toString()) } ?: throw No("no field is in use. Say which `element` to type in")
        if (!node.isEditable) throw No("that isn't a field you can type in. Tap it first, then read the screen")
        if (node.isPassword) throw No("that's a password field. Only the user can fill it in: ask them", "only you can fill in passwords")
        val enter = args.optBoolean("enter")
        val app = node.packageName.toString()
        val send = enter && Guard.enterSends(node.viewIdResourceName, node.hintText, node.contentDescription, node.text.takeIf { node.isShowingHintText })
        if (send) sure("Send “${Seen.clean(text, 200)}”?", app)
        val before = if (args.optBoolean("add") && !node.isShowingHintText) node.text?.toString().orEmpty() else ""
        if (!node.isFocused) node.performAction(Node.ACTION_FOCUS)
        val old = node.text?.toString().orEmpty()
        // Web pages now and then ignore it while the keyboard is still busy with the field: then once more, from empty.
        if (!fill(node, before + text) && !(fill(node, "") && fill(node, before + text))) {
            node.refresh()
            if (node.text?.toString().orEmpty() == old || node.text.isNullOrEmpty()) throw No("${name(app)} didn't take the text. Tap the field first, then read the screen")
            // Some fields rewrite what's typed, like phone numbers. The screen shows what it says now.
        }
        if (enter) {
            settle()
            node.refresh()
            // Filling the field took a while: you may have pressed Stop.
            ready()
            if (!node.performAction(AccessibilityAction.ACTION_IME_ENTER.id)) return after("Typed ${text.length} characters, but ${name(app)} has no enter there")
        }
        // Not the text itself: the activity list stays on the phone, but it needn't hold your messages.
        settle()
        val now = if (!enter && node.refresh() && !node.isShowingHintText) node.text?.toString() else null
        return after("Typed ${text.length} characters" + if (enter) " and pressed enter" else if (now != null && now != before + text) ". But the field now says something else, so look at it" else "")
    }

    /** Put text in a field, and see that it's there. */
    private fun fill(node: Node, text: String): Boolean {
        if (!node.performAction(Node.ACTION_SET_TEXT, Bundle().apply { putCharSequence(Node.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text) })) return false
        repeat(10) {
            Thread.sleep(80)
            node.refresh()
            if ((if (node.isShowingHintText) "" else node.text?.toString().orEmpty()) == text) return true
        }
        return false
    }

    private fun keyboard(): Rect? =
        windows.firstOrNull { it.type == AccessibilityWindowInfo.TYPE_INPUT_METHOD }?.let { Rect().also(it::getBoundsInScreen) }?.takeIf { !it.isEmpty }

    /** A swipe over the keyboard would type. It comes back when a field is tapped. */
    private fun hideKeyboard(): Boolean {
        if (keyboard() == null) return false
        softKeyboardController.showMode = SHOW_MODE_HIDDEN
        val from = SystemClock.uptimeMillis()
        while (keyboard() != null && SystemClock.uptimeMillis() - from < 2_000) Thread.sleep(50)
        settle()
        return true
    }

    private fun scroll(args: JSONObject): Pair<String, String> {
        val to = args.getString("to")
        val hid = hideKeyboard()
        try {
            return scrollTo(to, args)
        } finally {
            if (hid) softKeyboardController.showMode = SHOW_MODE_AUTO
        }
    }

    private fun scrollTo(to: String, args: JSONObject): Pair<String, String> {
        val given = element(args)
        if (given == null) use(last?.app ?: throw No("read the screen first"))
        val list = given?.let { g -> generateSequence(g) { it.parent }.firstOrNull { it.isScrollable } } ?: root()?.let { biggest(it, to) }
        val (exact, rough) = when (to) {
            "down" -> AccessibilityAction.ACTION_SCROLL_DOWN to Node.ACTION_SCROLL_FORWARD
            "up" -> AccessibilityAction.ACTION_SCROLL_UP to Node.ACTION_SCROLL_BACKWARD
            "right" -> AccessibilityAction.ACTION_SCROLL_RIGHT to Node.ACTION_SCROLL_FORWARD
            "left" -> AccessibilityAction.ACTION_SCROLL_LEFT to Node.ACTION_SCROLL_BACKWARD
            else -> throw No("`to` is down, up, left or right")
        }
        val can = list?.actionList.orEmpty().map { it.id }
        val before = root()?.let(::places)
        val scrolled = when {
            // Web pages jump back to the same place when they're asked like this. A finger works.
            list == null || list.className == "android.webkit.WebView" -> false
            exact.id in can -> list.performAction(exact.id)
            (to == "down" || to == "up") && rough in can -> list.performAction(rough)
            else -> false
        }
        fun moved(): Boolean {
            // Long lists glide on for a while.
            Thread.sleep(500)
            settle()
            return root()?.let(::places) != before
        }
        if (!(scrolled && moved())) {
            // It only knows fingers, or it's at its end.
            val b = Rect().also { r -> (list ?: root())?.getBoundsInScreen(r) }
            val (dx, dy) = when (to) {
                "down" -> 0 to -b.height() / 3
                "up" -> 0 to b.height() / 3
                "right" -> -b.width() / 3 to 0
                else -> b.width() / 3 to 0
            }
            stroke(b.centerX() - dx, b.centerY() - dy, b.centerX() + dx, b.centerY() + dy, 800)
            if (!moved()) return after("Nothing seems to have moved: this may be the end")
        }
        return after("Scrolled $to")
    }

    /** Where everything is, to see if it moved. */
    private fun places(root: Node): Int {
        var sum = 0
        fun visit(n: Node, depth: Int) {
            if (depth > 60 || !n.isVisibleToUser) return
            sum = sum * 31 + Rect().also(n::getBoundsInScreen).hashCode()
            sum = sum * 31 + (n.text?.toString() ?: "").hashCode()
            for (i in 0 until n.childCount) n.getChild(i)?.let { visit(it, depth + 1) }
        }
        visit(root, 0)
        return sum
    }

    private fun biggest(root: Node, to: String): Node? {
        var best: Node? = null
        var most = 0
        fun visit(n: Node, depth: Int) {
            if (depth > 60 || !n.isVisibleToUser) return
            if (n.isScrollable) {
                val b = Rect().also(n::getBoundsInScreen)
                val sideways = n.actionList.any { it == AccessibilityAction.ACTION_SCROLL_LEFT || it == AccessibilityAction.ACTION_SCROLL_RIGHT }
                val size = b.width() * b.height() / if (sideways == (to == "left" || to == "right")) 1 else 4
                if (size > most) {
                    most = size
                    best = n
                }
            }
            for (i in 0 until n.childCount) n.getChild(i)?.let { visit(it, depth + 1) }
        }
        visit(root, 0)
        return best
    }

    private fun press(button: String): Pair<String, String> {
        val action = when (button) {
            "back" -> GLOBAL_ACTION_BACK
            "home" -> GLOBAL_ACTION_HOME
            "recents" -> GLOBAL_ACTION_RECENTS
            "notifications" -> GLOBAL_ACTION_NOTIFICATIONS
            "quick_settings" -> GLOBAL_ACTION_QUICK_SETTINGS
            else -> throw No("there's no button `$button`")
        }
        if (button == "notifications" || button == "quick_settings") enter(SHADE)
        if (button == "back") front()?.let(::enter)
        if (!performGlobalAction(action)) throw No("the phone didn't take that")
        return after("Pressed ${button.replace('_', ' ')}")
    }

    private fun stroke(x1: Int, y1: Int, x2: Int, y2: Int, ms: Long) {
        ready()
        keyboard()?.let { if (it.contains(x1, y1) || it.contains(x2, y2)) throw No("the keyboard covers that place. Press back to close it, then read the screen") }
        // What a finger would hit: a notification may have slid over the app you allowed.
        fun covered(): Boolean {
            val top = windows.filter { it.root?.packageName != packageName || it.type == AccessibilityWindowInfo.TYPE_APPLICATION }
                .filter { w -> Rect().also(w::getBoundsInScreen).contains(x1, y1) }.maxByOrNull { it.layer }
            return top != null && top.root?.packageName?.toString() != front()
        }
        // This app's own question may still be closing.
        val from = SystemClock.uptimeMillis()
        while (covered()) if (SystemClock.uptimeMillis() - from < 1_000) Thread.sleep(50) else throw No("something else covers that place, like a notification. Read the screen, or wait until it's gone")
        val path = Path().apply {
            moveTo(x1.toFloat().coerceAtLeast(0f), y1.toFloat().coerceAtLeast(0f))
            if (x1 != x2 || y1 != y2) lineTo(x2.toFloat().coerceAtLeast(0f), y2.toFloat().coerceAtLeast(0f))
        }
        val ended = CountDownLatch(1)
        var ok = false
        val sent = dispatchGesture(
            GestureDescription.Builder().addStroke(GestureDescription.StrokeDescription(path, 0, ms)).build(),
            object : GestureResultCallback() {
                override fun onCompleted(d: GestureDescription?) { ok = true; ended.countDown() }
                override fun onCancelled(d: GestureDescription?) = ended.countDown()
            },
            main,
        )
        if (!sent || !ended.await(5, TimeUnit.SECONDS) || !ok) throw No("the touch was interrupted. Read the screen and try again")
    }

    // ───────────────────────────── apps ─────────────────────────────

    private fun apps(search: String): String {
        val all = launchable(this).filter { (app, name) -> !Guard.offLimits(app) && (search.isBlank() || name.contains(search, true) || app.contains(search, true)) }
        if (all.isEmpty()) return "No app with “${Seen.clean(search, 40)}” in its name"
        return all.joinToString("\n") { (app, name) -> "- $name ($app)" + if (Store.access[app] == Access.Never) ", not allowed by the user" else "" }
    }

    private fun open(want: String): Pair<String, String> {
        val all = launchable(this)
        val found = all.filter { it.first == want }.ifEmpty { all.filter { it.second.equals(want.trim(), true) } }.ifEmpty { all.filter { it.second.contains(want.trim(), true) } }
        if (found.isEmpty()) throw No("there's no app called “${Seen.clean(want, 40)}”. `apps` lists them")
        if (found.size > 1) throw No("which one? ${found.joinToString { "${it.second} (${it.first})" }}")
        val (app, name) = found[0]
        enter(app)
        startActivity(packageManager.getLaunchIntentForPackage(app)!!.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED))
        return after("Opened $name", app)
    }

    private fun link(url: String): Pair<String, String> {
        if (!Guard.link(url)) throw No("only web addresses can be opened, starting with https:// or http://")
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).addCategory(Intent.CATEGORY_BROWSABLE).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val app = packageManager.resolveActivity(intent, 0)?.activityInfo?.packageName ?: throw No("no app opens that address")
        // "android" is Android asking which app to use.
        if (app != "android") {
            enter(app)
            intent.setPackage(app)
        }
        startActivity(intent)
        return after("Opened ${Seen.clean(url, 100)}", app.takeIf { it != "android" })
    }

    companion object {
        /** Is it turned on? */
        var on by mutableStateOf(false)
            private set

        private var me: PhoneService? = null

        /** This app's own screen says it already. */
        fun hidePill() { me?.overlay?.working(null) }

        /** Stop from inside the app: the same as the button on top of other apps. */
        fun stop() = me?.stopAgent() ?: Store.pause(true)

        private const val SHADE = "com.android.systemui"
        private const val STOPPED = "the user stopped phone control. Don't try again: ask them, and they can turn it back on in the ezharness app"

        /** What people call an app. */
        fun label(context: Context, app: String): String = when {
            app == SHADE -> "Notifications and quick settings"
            Guard.settingsSearch(app) -> "Settings search"
            else -> context.packageManager.run { runCatching { getApplicationLabel(getApplicationInfo(app, 0)).toString() }.getOrDefault(app) }
        }

        /** The apps with an icon, by name. */
        fun launchable(context: Context): List<Pair<String, String>> {
            val pm = context.packageManager
            return pm.queryIntentActivities(Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER), 0)
                .map { it.activityInfo.packageName to it.loadLabel(pm).toString() }.distinctBy { it.first }.sortedBy { it.second.lowercase() }
        }
    }
}
