package one.calypsocloud.ezharness.ui

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import one.calypsocloud.ezharness.R

private val corner = RoundedCornerShape(Ez.Radius)
val T: androidx.compose.material3.Typography @Composable get() = MaterialTheme.typography

@Composable
fun Say(text: String, style: TextStyle = T.bodyMedium, color: Color = Ez.Dim, modifier: Modifier = Modifier, oneLine: Boolean = false) =
    Text(text, modifier, color, style = style, maxLines = if (oneLine) 1 else Int.MAX_VALUE, overflow = TextOverflow.Ellipsis)

@Composable
fun Title(text: String, sub: String? = null) = Column(Modifier.padding(top = 20.dp, bottom = 20.dp)) {
    Text(text, Modifier.semantics { heading() }, Ez.Ink, style = T.headlineMedium)
    sub?.let { Say(it, modifier = Modifier.padding(top = 4.dp)) }
}

/** The brand row of every ez app: the mark, the name, and where you are. */
@Composable
fun Brand(scope: String? = null) = Row(Modifier.padding(top = 16.dp, bottom = if (scope == null) 0.dp else 20.dp), verticalAlignment = Alignment.CenterVertically) {
    Box(Modifier.size(28.dp).clip(corner).background(Ez.Raised), Alignment.Center) {
        Image(painterResource(R.drawable.mark), null, Modifier.requiredSize(56.dp), colorFilter = ColorFilter.tint(Ez.Accent))
    }
    Text("ezharness", Modifier.padding(start = 10.dp).semantics { heading() }, Ez.Ink, style = T.titleMedium.copy(fontWeight = FontWeight.SemiBold))
    if (scope != null) {
        Box(Modifier.padding(horizontal = 12.dp).size(1.dp, 16.dp).background(Ez.LineStrong))
        Say(scope, T.bodySmall, Ez.Mute, Modifier.weight(1f), oneLine = true)
    }
}

/** What a group is, and maybe where to see the rest of it. */
@Composable
fun Section(text: String, more: String? = null, onMore: () -> Unit = {}, top: Dp = 28.dp) = Row(Modifier.padding(top = if (more == null) top else top - 14.dp, bottom = if (more == null) 8.dp else 0.dp), verticalAlignment = Alignment.CenterVertically) {
    Text(text, Modifier.weight(1f).semantics { heading() }, Ez.Mute, style = T.labelMedium)
    if (more != null) Box(Modifier.heightIn(min = 48.dp).clip(corner).clickable(role = Role.Button, onClick = onMore).padding(start = 16.dp), Alignment.Center) { Text(more, color = Ez.Accent, style = T.labelMedium) }
}

@Composable
fun Line() = Box(Modifier.fillMaxWidth().height(1.dp).background(Ez.Line))

@Composable
fun Card(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) =
    Column(modifier.fillMaxWidth().clip(corner).background(Ez.Surface).border(1.dp, Ez.Line, corner).padding(18.dp), content = content)

enum class Look { Main, Plain, Danger }

/** One height, one shape. Only the colour differs, and one per screen is filled. */
@Composable
fun Btn(text: String, look: Look = Look.Plain, enabled: Boolean = true, modifier: Modifier = Modifier, onClick: () -> Unit) {
    val touch = remember { MutableInteractionSource() }
    val pressed by touch.collectIsPressedAsState()
    val size by animateFloatAsState(if (pressed) .97f else 1f, tween(Ez.FAST), label = "press")
    val (fill, ink, line) = when {
        !enabled -> Triple(Color.Transparent, Ez.Mute, Ez.Line)
        look == Look.Main -> Triple(Ez.Accent, Ez.AccentInk, Ez.Accent)
        look == Look.Danger -> Triple(Ez.BadDim, Ez.Bad, Ez.Bad.copy(alpha = .4f))
        else -> Triple(Ez.Raised, Ez.Ink, Ez.LineStrong)
    }
    Box(
        modifier.scale(size).heightIn(min = 48.dp).clip(corner).background(fill).border(BorderStroke(1.dp, line), corner)
            .clickable(touch, androidx.compose.material3.ripple(), enabled, role = Role.Button, onClick = onClick).padding(horizontal = 18.dp, vertical = 12.dp),
        Alignment.Center,
    ) { Text(text, color = ink, style = T.labelLarge, textAlign = TextAlign.Center) }
}

@Composable
fun Dot(color: Color, size: Int = 8) = Box(Modifier.size(size.dp).clip(CircleShape).background(color))

/** A pale pair: tint, and text in the same hue. */
@Composable
fun Notice(text: String, ink: Color = Ez.Bad, fill: Color = Ez.BadDim, modifier: Modifier = Modifier) =
    Text(text, modifier.fillMaxWidth().clip(corner).background(fill).padding(14.dp), ink, style = T.bodyMedium)

@Composable
fun Field(value: String, label: String, hint: String, keys: KeyboardOptions, style: TextStyle = T.bodyLarge, onDone: () -> Unit = {}, shown: VisualTransformation = VisualTransformation.None, onChange: (String) -> Unit) {
    val touch = remember { MutableInteractionSource() }
    val focused by touch.collectIsFocusedAsState()
    val line by animateColorAsState(if (focused) Ez.Accent else Ez.LineStrong, tween(Ez.FAST), label = "line")
    Text(label, Modifier.padding(bottom = 6.dp), Ez.Dim, style = T.labelMedium)
    BasicTextField(
        value, onChange, Modifier.fillMaxWidth().semantics { contentDescription = label },
        singleLine = true, textStyle = style.copy(color = Ez.Ink), cursorBrush = SolidColor(Ez.Accent), interactionSource = touch,
        visualTransformation = shown, keyboardOptions = keys, keyboardActions = KeyboardActions(onAny = { onDone() }),
        decorationBox = { inner ->
            Box(Modifier.fillMaxWidth().heightIn(min = 52.dp).clip(corner).background(Ez.Raised).border(1.dp, line, corner).padding(horizontal = 14.dp, vertical = 12.dp), Alignment.CenterStart) {
                if (value.isEmpty()) Text(hint, color = Ez.Mute, style = style)
                inner()
            }
        },
    )
}

/** Green when on, as everywhere in ez. */
@Composable
fun Toggle(title: String, sub: String?, on: Boolean, onChange: (Boolean) -> Unit) {
    val at by animateDpAsState(if (on) 20.dp else 0.dp, tween(Ez.BASE), label = "knob")
    val fill by animateColorAsState(if (on) Ez.Ok else Ez.LineStrong, tween(Ez.BASE), label = "track")
    Row(Modifier.fillMaxWidth().toggleable(on, role = Role.Switch, onValueChange = onChange).padding(vertical = 14.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f).padding(end = 16.dp)) {
            Text(title, color = Ez.Ink, style = T.titleMedium)
            sub?.let { Say(it, T.bodySmall, Ez.Mute, Modifier.padding(top = 2.dp)) }
        }
        Box(Modifier.width(48.dp).height(28.dp).clip(CircleShape).background(fill).padding(4.dp)) {
            Box(Modifier.offset(x = at).size(20.dp).clip(CircleShape).background(Color.White))
        }
    }
}

/** The mark of every choice: a thin accent line as wide as its label. */
@Composable
fun Choice(text: String, on: Boolean, modifier: Modifier = Modifier, onClick: () -> Unit) {
    val line by animateColorAsState(if (on) Ez.Accent else Color.Transparent, tween(Ez.BASE), label = "mark")
    val ink by animateColorAsState(if (on) Ez.Ink else Ez.Mute, tween(Ez.BASE), label = "ink")
    Box(modifier.heightIn(min = 48.dp).selectable(on, role = Role.Tab, onClick = onClick), Alignment.Center) {
        Column(Modifier.width(IntrinsicSize.Max), horizontalAlignment = Alignment.CenterHorizontally) {
            Text(text, color = ink, style = T.labelMedium, maxLines = 1)
            Box(Modifier.padding(top = 5.dp).fillMaxWidth().height(1.5.dp).background(line))
        }
    }
}
