package one.calypsocloud.ezharness

import android.graphics.Rect
import android.view.accessibility.AccessibilityNodeInfo as Node

/** An element as the agent sees it. No Android in here, so it's easy to test. */
data class Seen(
    val kind: String,
    val label: String,
    val value: String? = null,
    val on: Boolean? = null,
    val focused: Boolean = false,
    val enabled: Boolean = true,
    val selected: Boolean = false,
    val secret: Boolean = false,
    /** What its app calls it inside, for one without a label. */
    val id: String = "",
) {
    fun line(n: Int): String = buildString {
        append("[$n] $kind")
        if (label.isNotEmpty()) append(" \"${clean(label, 300)}\"")
        if (label.isEmpty() && id.isNotEmpty()) append(" (${clean(id, 40)})")
        if (secret) append(", a password (hidden)") else if (!value.isNullOrEmpty()) append(" = \"${clean(value, 500)}\"")
        on?.let { append(if (it) ", on" else ", off") }
        if (selected) append(", selected")
        if (focused) append(", in use")
        if (!enabled) append(", disabled")
    }

    companion object {
        fun clean(s: String, max: Int): String = s.replace(Regex("""\s+"""), " ").trim().let { if (it.length > max) it.take(max) + "…" else it }
    }
}

/** A picture of a part of the screen, made smaller, and the way back from it. No Android in here either. */
class Zoom private constructor(private val left: Int, private val top: Int, val width: Int, val height: Int, val scale: Float) {
    /** The place on the screen for one in the picture, if it's in there. */
    fun real(x: Int, y: Int): Pair<Int, Int>? =
        if (x !in 0 until width || y !in 0 until height) null else left + ((x + .5f) / scale).toInt() to top + ((y + .5f) / scale).toInt()

    companion object {
        /** Big enough to read small print, and not much more expensive than a long text. */
        private const val LONGEST = 1280

        fun of(left: Int, top: Int, width: Int, height: Int): Zoom {
            val s = minOf(1f, LONGEST.toFloat() / maxOf(width, height))
            return Zoom(left, top, (width * s).toInt().coerceAtLeast(1), (height * s).toInt().coerceAtLeast(1), s)
        }
    }
}

/** What was on the screen when the agent last looked, by number. */
class Screen(val app: String, val nodes: List<Node>, val text: String) {
    companion object {
        private const val MOST = 350
        private const val DEEP = 60

        fun read(root: Node, app: String): Screen {
            val nodes = mutableListOf<Node>()
            val lines = mutableListOf<String>()
            visit(root, 0, false) { node, seen ->
                if (nodes.size < MOST) {
                    nodes += node
                    lines += seen.line(nodes.size)
                }
                nodes.size < MOST
            }
            if (nodes.size >= MOST) lines += "… and more. Scroll, or open a part of it."
            if (lines.isEmpty()) lines += "(nothing that can be read: it may still be loading, or it only draws pictures)"
            return Screen(app, nodes, lines.joinToString("\n"))
        }

        fun useful(n: Node) = n.isClickable || n.isLongClickable || n.isCheckable || n.isEditable
        fun own(n: Node): String = (n.contentDescription?.takeIf { it.isNotBlank() } ?: n.text.takeIf { !n.isPassword && !n.isEditable } ?: "").toString().trim()

        /** What a button without a text of its own says: the texts inside it. */
        fun label(n: Node): String = own(n).ifEmpty { inside(n, 0).distinct().joinToString(" · ") }

        private fun inside(n: Node, depth: Int): List<String> {
            if (depth > 8) return emptyList()
            return (0 until n.childCount).mapNotNull(n::getChild).filter { it.isVisibleToUser }.flatMap { c ->
                val t = own(c)
                (if (t.isEmpty()) emptyList() else listOf(t)) + if (useful(c)) emptyList() else inside(c, depth + 1)
            }
        }

        /** `told`: a button around it already said the texts. */
        private fun visit(n: Node, depth: Int, told: Boolean, add: (Node, Seen) -> Boolean): Boolean {
            if (depth > DEEP || !n.isVisibleToUser) return true
            var toldNow = told
            val use = useful(n)
            if (use || n.isScrollable || !told && own(n).isNotEmpty()) {
                val label = if (n.isEditable) (n.hintText ?: n.contentDescription ?: "").toString() else if (use) label(n) else own(n)
                // A whole page can be one big "button". Then its texts get lines of their own.
                val page = use && label.length > 300
                val box = Rect().also(n::getBoundsInScreen)
                if (!box.isEmpty && !(use && label.isEmpty() && box.width() < 8)) {
                    val seen = Seen(
                        kind = kind(n), label = if (page) "" else label,
                        value = if (n.isEditable && !n.isPassword && !n.isShowingHintText) n.text?.toString() else null,
                        on = if (n.isCheckable) checked(n) else null,
                        focused = n.isEditable && n.isFocused, enabled = n.isEnabled, selected = n.isSelected, secret = n.isPassword,
                        id = n.viewIdResourceName?.substringAfterLast('/').orEmpty(),
                    )
                    if (!add(n, seen)) return false
                }
                if (use) toldNow = !page
            }
            for (i in 0 until n.childCount) {
                val c = n.getChild(i) ?: continue
                if (!visit(c, depth + 1, toldNow, add)) return false
            }
            return true
        }

        @Suppress("DEPRECATION") // Its replacement needs Android 16.
        private fun checked(n: Node) = n.isChecked

        private fun kind(n: Node): String {
            val c = n.className?.toString()?.substringAfterLast('.').orEmpty()
            return when {
                n.isEditable -> "field"
                n.isCheckable -> if ("Radio" in c) "option" else "switch"
                n.isClickable || n.isLongClickable -> if (n.isScrollable) "list" else "button"
                n.isScrollable -> "list"
                "Image" in c -> "picture"
                else -> "text"
            }
        }
    }
}
