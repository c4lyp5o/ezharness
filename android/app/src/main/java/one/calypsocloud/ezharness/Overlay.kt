package one.calypsocloud.ezharness

import android.accessibilityservice.AccessibilityService
import android.annotation.SuppressLint
import android.graphics.PixelFormat
import android.graphics.Rect
import android.view.WindowInsets
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.content.res.ColorStateList
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView
import androidx.compose.ui.graphics.toArgb
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import one.calypsocloud.ezharness.ui.Ez

/**
 * What shows on top of other apps: that the agent is working, with a Stop button, and the questions.
 * An accessibility service may draw these without another permission.
 */
@SuppressLint("ClickableViewAccessibility", "SetTextI18n")
class Overlay(private val service: AccessibilityService, private val onStop: () -> Unit) {
    private val main = Handler(Looper.getMainLooper())
    private val windows = service.getSystemService(WindowManager::class.java)
    private val density = service.resources.displayMetrics.density
    private var pill: LinearLayout? = null
    private var pillText: TextView? = null
    private var pillAt = LayoutParams(false)
    private var card: View? = null
    @Volatile private var answer: ((Int) -> Unit)? = null

    private fun dp(n: Int) = (n * density).toInt()

    @Suppress("FunctionName")
    private fun LayoutParams(wide: Boolean) = WindowManager.LayoutParams(
        if (wide) WindowManager.LayoutParams.MATCH_PARENT else WindowManager.LayoutParams.WRAP_CONTENT,
        WindowManager.LayoutParams.WRAP_CONTENT,
        WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
        // Not focusable, so the app underneath stays the one in use. The screen stays on meanwhile.
        WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON,
        PixelFormat.TRANSLUCENT,
    )

    private fun box(fill: Int, line: Int? = null, radius: Int = 6) = GradientDrawable().apply {
        setColor(fill)
        cornerRadius = dp(radius).toFloat()
        line?.let { setStroke(dp(1), it) }
    }

    private fun text(s: String, size: Float, color: Int, weight: Int = 400) = TextView(service).apply {
        text = s
        textSize = size
        setTextColor(color)
        typeface = service.resources.getFont(R.font.public_sans)
        // The font holds every weight. Android doesn't pick one by itself.
        fontVariationSettings = "'wght' $weight"
    }

    /** A button that only a finger, or a screen reader's user, can press: never the agent's own taps. */
    private fun button(label: String, main: Boolean, danger: Boolean = false, act: () -> Unit) =
        text(label, 14f, (if (main) Ez.AccentInk else if (danger) Ez.Bad else Ez.Ink).toArgb(), 600).apply {
            gravity = Gravity.CENTER
            minHeight = dp(48)
            setPadding(dp(16), 0, dp(16), 0)
            val fill = box((if (main) Ez.Accent else if (danger) Ez.BadDim else Ez.Raised).toArgb(), if (main) null else Ez.LineStrong.toArgb())
            background = RippleDrawable(ColorStateList.valueOf(Ez.Mute.copy(alpha = .3f).toArgb()), fill, null)
            filterTouchesWhenObscured = true
            setOnTouchListener { _, e -> Guard.madeByService(e.flags, e.deviceId) }
            setOnClickListener { act() }
        }

    fun working(on: String?) = main.post {
        if (on == null) {
            pill?.let(windows::removeView)
            pill = null
            return@post
        }
        val say = "Agent is using $on"
        if (pill != null) {
            pillText?.text = say
            return@post
        }
        val row = LinearLayout(service).apply {
            gravity = Gravity.CENTER_VERTICAL
            background = box(Ez.Surface.toArgb(), Ez.LineStrong.toArgb())
            setPadding(dp(14), 0, dp(4), 0)
            elevation = dp(6).toFloat()
        }
        row.addView(View(service).apply { background = box(Ez.Accent.toArgb(), radius = 4) }, LinearLayout.LayoutParams(dp(8), dp(8)))
        pillText = text(say, 13f, Ez.Ink.toArgb(), 500).apply {
            setPadding(dp(10), 0, dp(8), 0)
            maxLines = 1
            maxWidth = dp(200)
            ellipsize = android.text.TextUtils.TruncateAt.END
        }
        row.addView(pillText)
        row.addView(button("Stop", main = false, danger = true, act = onStop).apply { minHeight = dp(40) }, LinearLayout.LayoutParams(-2, dp(40)).apply { setMargins(0, dp(4), 0, dp(4)) })
        pillAt = LayoutParams(false).apply {
            gravity = Gravity.TOP or Gravity.CENTER_HORIZONTAL
            y = dp(8)
        }
        // It may cover something you want to see: drag it away.
        var from = 0f
        var start = 0
        row.setOnTouchListener { _, e ->
            if (!Guard.madeByService(e.flags, e.deviceId)) when (e.actionMasked) {
                MotionEvent.ACTION_DOWN -> { from = e.rawY; start = pillAt.y }
                MotionEvent.ACTION_MOVE -> { pillAt.y = (start + e.rawY - from).toInt().coerceAtLeast(0); windows.updateViewLayout(row, pillAt) }
            }
            true
        }
        windows.addView(row, pillAt)
        pill = row
    }

    /** The bar as it is once the main thread did what it was asked: it may just have come up. */
    private fun bar(): LinearLayout? {
        var row: LinearLayout? = null
        val done = CountDownLatch(1)
        main.post { row = pill; done.countDown() }
        done.await(1, TimeUnit.SECONDS)
        return row
    }

    /** Let the agent's own tap through to the app under the pill. */
    fun <T> aside(x: Int, y: Int, tap: () -> T): T {
        val row = bar() ?: return tap()
        val at = IntArray(2).also(row::getLocationOnScreen)
        if (!Rect(at[0], at[1], at[0] + row.width, at[1] + row.height).contains(x, y)) return tap()
        fun touchable(on: Boolean) {
            val done = CountDownLatch(1)
            main.post {
                val not = WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
                pillAt.flags = if (on) pillAt.flags and not.inv() else pillAt.flags or not
                if (pill === row) windows.updateViewLayout(row, pillAt)
                done.countDown()
            }
            done.await(1, TimeUnit.SECONDS)
            Thread.sleep(80)
        }
        touchable(false)
        try {
            return tap()
        } finally {
            touchable(true)
        }
    }

    /** Take a picture without the bar in it. */
    fun <T> hidden(take: () -> T): T {
        val row = bar() ?: return take()
        fun show(how: Int) {
            val done = CountDownLatch(1)
            main.post { row.visibility = how; done.countDown() }
            done.await(1, TimeUnit.SECONDS)
        }
        show(View.INVISIBLE)
        Thread.sleep(80)
        try {
            return take()
        } finally {
            show(View.VISIBLE)
        }
    }

    /** Ask, and wait. The number of the choice, or -1 if nobody answered in time. */
    fun ask(title: String, body: String, choices: List<String>): Int {
        val done = CountDownLatch(1)
        var picked = -1
        answer = { picked = it; done.countDown() }
        main.post {
            val v = LinearLayout(service).apply {
                orientation = LinearLayout.VERTICAL
                background = box(Ez.Surface.toArgb(), Ez.LineStrong.toArgb(), 12)
                setPadding(dp(20), dp(18), dp(20), dp(14))
                elevation = dp(12).toFloat()
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_ASSERTIVE
            }
            v.addView(text("Your agent asks", 12f, Ez.Accent.toArgb(), 600))
            v.addView(text(title, 18f, Ez.Ink.toArgb(), 600).apply { setPadding(0, dp(4), 0, dp(6)) })
            v.addView(text(body, 14f, Ez.Dim.toArgb()).apply { setPadding(0, 0, 0, dp(14)); maxLines = 8 })
            choices.forEachIndexed { i, c ->
                v.addView(button(c, main = i == 0) { answer?.invoke(i) }, LinearLayout.LayoutParams(-1, dp(48)).apply { bottomMargin = dp(8) })
            }
            val at = LayoutParams(true).apply {
                gravity = Gravity.BOTTOM
                horizontalMargin = 0f
                y = dp(12) + windows.currentWindowMetrics.windowInsets.getInsetsIgnoringVisibility(WindowInsets.Type.navigationBars()).bottom
                width = minOf(service.resources.displayMetrics.widthPixels - dp(24), dp(480))
            }
            if (answer != null) {
                windows.addView(v, at)
                card = v
            }
        }
        done.await(ASK, TimeUnit.SECONDS)
        answer = null
        val away = CountDownLatch(1)
        main.post {
            card?.let(windows::removeViewImmediate)
            card = null
            away.countDown()
        }
        away.await(1, TimeUnit.SECONDS)
        return picked
    }

    /** Stop was pressed while a question was open. */
    fun dismiss() {
        answer?.invoke(-1)
    }

    private companion object {
        const val ASK = 90L
    }
}
