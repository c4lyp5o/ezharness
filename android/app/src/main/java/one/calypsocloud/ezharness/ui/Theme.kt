@file:OptIn(androidx.compose.ui.text.ExperimentalTextApi::class)

package one.calypsocloud.ezharness.ui

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.LineBreak
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import one.calypsocloud.ezharness.R
import one.calypsocloud.ezharness.Store

/** The ez house style, with the same tokens as ezharness in the browser (web/input.css). Dark, unless you choose light. */
object Ez {
    private fun of(dark: Long, light: Long) = Color(if (Store.light) light else dark)

    val Bg get() = of(0xFF131316, 0xFFF6F6F4)
    val Surface get() = of(0xFF18181B, 0xFFFFFFFF)
    val Raised get() = of(0xFF212024, 0xFFF1F1EF)
    val Line get() = of(0xFF26252A, 0xFFE7E6E2)
    val LineStrong get() = of(0xFF38373D, 0xFFD4D3CE)
    val Ink get() = of(0xFFF2F2F3, 0xFF141414)
    val Dim get() = of(0xFFC2C2C6, 0xFF3D3F44)
    val Mute get() = of(0xFF8B8C93, 0xFF64676D)
    val Accent get() = of(0xFFF2B84B, 0xFF9A6208)
    val AccentInk get() = of(0xFF1D1503, 0xFFFFFFFF)
    val Ok get() = of(0xFF4FB08E, 0xFF217A4F)
    val OkDim get() = of(0xFF17292A, 0xFFDEF6E6)
    val Warn get() = of(0xFFE0AD4A, 0xFF8F4A0C)
    val WarnDim get() = of(0xFF2B2414, 0xFFFDF4DC)
    val Bad get() = of(0xFFEC6A80, 0xFFC0262D)
    val BadDim get() = of(0xFF2E1A20, 0xFFFDEBE8)

    val Radius = 6.dp
    const val FAST = 140
    const val BASE = 220
}

private val PublicSans = FontFamily(
    listOf(FontWeight.Normal, FontWeight.Medium, FontWeight.SemiBold).map {
        Font(R.font.public_sans, it, variationSettings = FontVariation.Settings(FontVariation.weight(it.weight)))
    },
)

private fun t(size: Float, weight: FontWeight, line: Float, tracking: Float = 0f) =
    TextStyle(fontFamily = PublicSans, fontWeight = weight, fontSize = size.sp, lineHeight = line.sp, letterSpacing = tracking.sp, fontFeatureSettings = "tnum")

private val type = Typography(
    headlineMedium = t(28f, FontWeight.SemiBold, 34f, -0.6f).copy(lineBreak = LineBreak.Heading),
    headlineSmall = t(20f, FontWeight.SemiBold, 26f, -0.2f),
    titleMedium = t(16f, FontWeight.Medium, 22f),
    bodyLarge = t(16f, FontWeight.Normal, 24f),
    bodyMedium = t(14f, FontWeight.Normal, 21f),
    bodySmall = t(13f, FontWeight.Normal, 19f),
    labelLarge = t(15f, FontWeight.SemiBold, 20f),
    labelMedium = t(13f, FontWeight.Medium, 18f),
    labelSmall = t(12f, FontWeight.Medium, 16f),
)

@Composable
fun EzTheme(content: @Composable () -> Unit) {
    val scheme = (if (Store.light) lightColorScheme() else darkColorScheme()).copy(
        background = Ez.Bg, surface = Ez.Surface, onBackground = Ez.Ink, onSurface = Ez.Ink, primary = Ez.Accent, onPrimary = Ez.AccentInk, error = Ez.Bad, outline = Ez.LineStrong,
    )
    MaterialTheme(colorScheme = scheme, typography = type, content = content)
}
