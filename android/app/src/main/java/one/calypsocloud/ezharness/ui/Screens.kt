package one.calypsocloud.ezharness.ui

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import android.text.format.DateUtils
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.OffsetMapping
import androidx.compose.ui.text.input.TransformedText
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.graphics.drawable.toBitmap
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import one.calypsocloud.ezharness.Access
import one.calypsocloud.ezharness.BuildConfig
import one.calypsocloud.ezharness.Computer
import one.calypsocloud.ezharness.Guard
import one.calypsocloud.ezharness.Link
import one.calypsocloud.ezharness.PhoneService
import one.calypsocloud.ezharness.Store

private val TABS = listOf("Home", "Apps", "Activity", "Settings")

@Composable
fun Root() {
    var tab by rememberSaveable { mutableIntStateOf(0) }
    var pairing by rememberSaveable { mutableStateOf(false) }
    BackHandler(pairing || tab != 0) { if (pairing) pairing = false else tab = 0 }
    Column(Modifier.fillMaxSize().background(Ez.Bg).safeDrawingPadding(), horizontalAlignment = Alignment.CenterHorizontally) {
        AnimatedContent(
            if (pairing) -1 else tab, Modifier.weight(1f).widthIn(max = 640.dp),
            transitionSpec = { fadeIn(tween(Ez.BASE)) + slideInVertically(tween(Ez.BASE)) { 16 } togetherWith fadeOut(tween(Ez.FAST)) }, label = "screen",
        ) { at ->
            when (at) {
                -1 -> Page { Pair { pairing = false } }
                0 -> Page { Home({ pairing = true }) { tab = 2 } }
                1 -> Apps()
                2 -> Activity()
                else -> Page { SettingsScreen { pairing = true } }
            }
        }
        if (!pairing) {
            Line()
            Row(Modifier.widthIn(max = 640.dp).fillMaxWidth().padding(vertical = 4.dp)) {
                TABS.forEachIndexed { i, name -> Choice(name, i == tab, Modifier.weight(1f)) { tab = i } }
            }
        }
    }
}

@Composable
private fun Page(content: @Composable ColumnScope.() -> Unit) =
    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = 20.dp).padding(bottom = 24.dp), content = content)

// ───────────────────────────── home ─────────────────────────────

@Composable
private fun Home(pair: () -> Unit, activity: () -> Unit) {
    val context = LocalContext.current
    val computer = Store.computer
    if (computer == null || !PhoneService.on) return Setup(computer, pair)

    Brand(computer.name)
    val s = Link.state
    val (color, head, sub) = when {
        Store.paused -> Triple(Ez.Bad, "Stopped", "Your agent can't use this phone.")
        s is Link.State.On -> Triple(Ez.Ok, "Ready", "Connected since ${clock(context, s.since)}. Ask your agent to do something on your phone.")
        s is Link.State.Forgotten -> Triple(Ez.Bad, "Not paired", "${computer.name} removed this phone.")
        s is Link.State.Stranger -> Triple(Ez.Bad, "Not your computer", "Something else answers at ${computer.host}. Nothing was sent to it. If you set up ${computer.name} again, pair again.")
        else -> Triple(Ez.Warn, "Waiting for ${computer.name}", "It connects by itself when your agent uses this phone.")
    }
    Card {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Dot(color, 10)
            Text(head, Modifier.padding(start = 10.dp), Ez.Ink, style = T.headlineSmall)
        }
        Say(sub, modifier = Modifier.padding(top = 8.dp))
        Spacer(Modifier.height(16.dp))
        when {
            Store.paused -> Btn("Allow again", Look.Main, modifier = Modifier.fillMaxWidth()) { Store.pause(false) }
            s is Link.State.Forgotten || s is Link.State.Stranger -> Btn("Pair again", Look.Main, modifier = Modifier.fillMaxWidth(), onClick = pair)
            else -> Btn("Stop", Look.Danger, modifier = Modifier.fillMaxWidth()) { PhoneService.stop() }
        }
    }

    Section("Recent", if (Store.log.size > 5) "See all" else null, activity)
    if (Store.log.isEmpty()) {
        Say("Nothing yet. Ask your agent:", color = Ez.Mute)
        for (s in listOf("Set a 10 minute timer on my phone", "How full is my phone's battery?")) Say("“$s”", T.bodyMedium, Ez.Ink, Modifier.padding(top = 8.dp))
    } else {
        Store.log.take(5).forEach { Deed(it) }
    }
}

@Composable
private fun Setup(computer: Computer?, pair: () -> Unit) {
    val context = LocalContext.current
    Brand()
    Title("Let your agent use your phone", "Ask for something. It opens the app, reads the screen, taps and types.")
    Step(1, "Pair with your computer", computer != null, if (computer != null) "Paired with ${computer.name}" else "ezharness runs there. Add its phone plugin first.") {
        Btn("Pair with a computer", Look.Main, modifier = Modifier.fillMaxWidth(), onClick = pair)
    }
    Spacer(Modifier.height(12.dp))
    Step(2, "Turn on phone access", PhoneService.on, "Android calls this accessibility. Choose ezharness, then turn it on.", active = computer != null || PhoneService.on) {
        Btn("Open settings", if (computer != null) Look.Main else Look.Plain, modifier = Modifier.fillMaxWidth()) { accessibility(context) }
        if (Build.VERSION.SDK_INT >= 33) {
            Say("Is the switch grey? Open App info, tap ⋮, then Allow restricted settings.", T.bodySmall, Ez.Mute, Modifier.padding(top = 14.dp, bottom = 8.dp))
            Btn("Open App info", modifier = Modifier.fillMaxWidth()) { appInfo(context) }
        }
    }
    Section("You stay in control")
    for (s in listOf(
        "It asks before it uses an app.",
        "It asks before steps like Send, Pay and Delete.",
        "It can't unlock your phone or fill in passwords.",
        "Stop is on the screen while it works.",
        "Your AI model gets what's on the screen. Don't allow private apps, such as your bank's.",
    )) Row(Modifier.padding(vertical = 6.dp)) {
        Box(Modifier.padding(top = 8.dp, end = 12.dp)) { Dot(Ez.Accent, 5) }
        Say(s)
    }
}

@Composable
private fun Step(n: Int, title: String, done: Boolean, sub: String, active: Boolean = true, action: @Composable ColumnScope.() -> Unit) = Card {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text(if (done) "✓" else "$n", Modifier.width(24.dp), if (done) Ez.Ok else Ez.Accent, style = T.headlineSmall)
        Text(title, color = Ez.Ink, style = T.titleMedium)
    }
    Say(sub, modifier = Modifier.padding(start = 24.dp, top = 6.dp))
    if (!done && active) {
        Spacer(Modifier.height(16.dp))
        action()
    }
}

// ───────────────────────────── pairing ─────────────────────────────

@Composable
private fun Pair(done: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var found by remember { mutableStateOf<List<kotlin.Pair<String, String>>?>(null) }
    var host by rememberSaveable { mutableStateOf(Store.computer?.host.orEmpty()) }
    var code by rememberSaveable { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(Unit) {
        while (true) {
            val now = withContext(Dispatchers.IO) { Link.find() }
            if (now.isNotEmpty() && host.isEmpty()) host = now[0].second
            found = now
            kotlinx.coroutines.delay(2_500)
        }
    }

    fun go() {
        val at = Guard.address(host)
        val typed = Guard.code(code)
        error = when {
            busy -> return
            at == null -> "That isn't an address. It looks like 192.168.1.20."
            typed.length != 12 -> "The code has 12 letters and numbers."
            else -> null
        }
        if (error != null || at == null) return
        busy = true
        scope.launch {
            try {
                Store.pair(withContext(Dispatchers.IO) { Link.pair(at.first, at.second, typed) })
                Link.reconnect()
                done()
            } catch (e: Link.Refused) {
                error = e.message?.replace("`", "")
            } catch (e: Exception) {
                error = "Pairing failed: ${e.message ?: e.javaClass.simpleName}"
            } finally {
                busy = false
            }
        }
    }

    Title("Pair with a computer")
    Say("Run this on your computer. It shows a code.")
    Text(
        PAIR,
        Modifier.padding(top = 10.dp).fillMaxWidth().clip(RoundedCornerShape(Ez.Radius)).background(Ez.Raised).clickable(onClickLabel = "Copy", role = Role.Button) { copy(context, PAIR) }.padding(14.dp),
        Ez.Ink, style = T.bodySmall.copy(fontFamily = FontFamily.Monospace),
    )
    Say("Tap to copy.", T.bodySmall, Ez.Mute, Modifier.padding(top = 6.dp, bottom = 22.dp))
    Field(
        code, "Code", "ABCD-EFGH-JKLM",
        KeyboardOptions(KeyboardCapitalization.Characters, autoCorrectEnabled = false, KeyboardType.Password, ImeAction.Go), T.headlineSmall.copy(letterSpacing = 1.sp), ::go,
        Dashes,
    ) {
        code = Guard.code(it).take(12)
        error = null
    }
    Spacer(Modifier.height(18.dp))
    Field(host, "Your computer's address", "192.168.1.20", KeyboardOptions(autoCorrectEnabled = false, keyboardType = KeyboardType.Uri, imeAction = ImeAction.Go), onDone = ::go) { host = it; error = null }
    Column(Modifier.padding(top = 8.dp)) {
        when {
            found == null -> Say("Looking for your computer…", T.bodySmall, Ez.Mute)
            found!!.isEmpty() -> Say("Not found by itself. Type the one your computer shows.", T.bodySmall, Ez.Mute)
            else -> found!!.forEach { (name, address) ->
                Row(Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(role = Role.Button) { host = address }, verticalAlignment = Alignment.CenterVertically) {
                    Dot(Ez.Ok)
                    Say("Found $name", T.bodySmall, Ez.Dim, Modifier.padding(start = 10.dp))
                }
            }
        }
    }
    error?.let { Notice(it, modifier = Modifier.padding(top = 14.dp)) }
    Spacer(Modifier.height(22.dp))
    Btn(if (busy) "Pairing…" else "Pair", Look.Main, !busy, Modifier.fillMaxWidth(), ::go)
    Spacer(Modifier.height(10.dp))
    Btn("Cancel", modifier = Modifier.fillMaxWidth(), onClick = done)
}

private const val PAIR = "python3 ~/.ezharness/plugins/phone/phone.py pair"

/** Shows the code in groups of four, without the dashes getting in the way of the cursor. */
private val Dashes = VisualTransformation { text ->
    TransformedText(
        AnnotatedString(text.text.chunked(4).joinToString("-")),
        object : OffsetMapping {
            override fun originalToTransformed(offset: Int) = offset + if (offset == 0) 0 else (offset - 1) / 4
            override fun transformedToOriginal(offset: Int) = offset - offset / 5
        },
    )
}

// ───────────────────────────── apps ─────────────────────────────

@Composable
private fun Apps() {
    val context = LocalContext.current
    var search by rememberSaveable { mutableStateOf("") }
    val all by produceState<List<kotlin.Pair<String, String>>?>(null) {
        value = withContext(Dispatchers.IO) {
            val icons = PhoneService.launchable(context).filter { !Guard.offLimits(it.first) }
            // You may have answered for an app without an icon. Then it's here too, to change your mind.
            val others = (listOf("com.android.systemui") + Store.access.keys - icons.map { it.first }.toSet()).distinct()
            others.map { it to PhoneService.label(context, it) } + icons
        }
    }
    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(horizontal = 20.dp)) {
        item {
            Title("Apps", "Choose what your agent may use. Ask checks with you each time.")
            Field(search, "Find an app", "Name", KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Done)) { search = it }
            Spacer(Modifier.height(10.dp))
        }
        val shown = all.orEmpty().filter { it.second.contains(search.trim(), true) }
        items(shown, key = { it.first }) { (app, name) ->
            val now = Guard.access(app, Store.access[app])
            Column {
                Row(Modifier.padding(top = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                    Icon(app)
                    Text(name, Modifier.padding(start = 12.dp).weight(1f), Ez.Ink, style = T.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                Row(Modifier.padding(start = 44.dp)) {
                    for (a in Access.entries) {
                        if (a == Access.Always && Guard.onlyForNow(app)) continue
                        Choice(a.name, now == a, Modifier.padding(end = 26.dp)) { Store.allow(app, a) }
                    }
                }
                Line()
            }
        }
        if (all != null && shown.isEmpty()) item { Say("No app with that name.", color = Ez.Mute, modifier = Modifier.padding(vertical = 20.dp)) }
        item { Spacer(Modifier.height(24.dp)) }
    }
}

@Composable
private fun Icon(app: String) {
    val context = LocalContext.current
    val picture by produceState<androidx.compose.ui.graphics.ImageBitmap?>(null, app) {
        value = withContext(Dispatchers.IO) { runCatching { context.packageManager.getApplicationIcon(app).toBitmap(96, 96).asImageBitmap() }.getOrNull() }
    }
    Box(Modifier.size(32.dp)) { picture?.let { Image(it, null, Modifier.fillMaxSize()) } }
}

// ───────────────────────────── activity ─────────────────────────────

@Composable
private fun Activity(context: Context = LocalContext.current) = LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(horizontal = 20.dp)) {
    item { Title("Activity", "What your agent did. The list stays on this phone, without what it typed.") }
    if (Store.log.isEmpty()) {
        item { Say("Nothing yet.", color = Ez.Mute) }
    } else {
        Store.log.groupBy { day(context, it.at) }.entries.forEachIndexed { i, (day, deeds) ->
            item { Section(day, top = if (i == 0) 0.dp else 28.dp) }
            items(deeds) { Deed(it, DateUtils.formatDateTime(context, it.at, DateUtils.FORMAT_SHOW_TIME)) }
        }
        item { Btn("Clear", modifier = Modifier.padding(vertical = 20.dp).fillMaxWidth()) { Store.clearLog() } }
    }
}

@Composable
private fun Deed(d: one.calypsocloud.ezharness.Did, at: String = clock(LocalContext.current, d.at)) = Column {
    Row(Modifier.padding(vertical = 11.dp), verticalAlignment = Alignment.Top) {
        Box(Modifier.padding(top = 7.dp, end = 12.dp)) { Dot(if (d.ok) Ez.Ok else Ez.Bad, 7) }
        Column(Modifier.weight(1f)) {
            Text(d.what, color = Ez.Ink, style = T.bodyMedium)
            if (d.app.isNotEmpty() && d.app !in d.what && d.what != "Pressed home") Say(d.app, T.bodySmall, Ez.Mute)
        }
        Say(at, T.bodySmall, Ez.Mute, Modifier.padding(start = 12.dp))
    }
    Line()
}

// ───────────────────────────── settings ─────────────────────────────

@Composable
private fun SettingsScreen(pair: () -> Unit) {
    val context = LocalContext.current
    var sure by remember { mutableStateOf(false) }
    Title("Settings")
    Toggle("Ask before final steps", "Such as Send, Pay, Install and Delete. It knows English and Malay buttons, and can miss some.", Store.askFinal, Store::askBeforeFinal)
    Line()
    Toggle("Follow full access", "When ezharness has full access, it doesn't ask here either, not even before Pay.", Store.followFull, Store::follow)
    Line()
    Toggle("Light theme", null, Store.light, Store::useLight)
    Line()
    Section("Computer")
    val c = Store.computer
    if (c == null) {
        Say("Not paired yet.")
        Btn("Pair with a computer", Look.Main, modifier = Modifier.padding(top = 14.dp).fillMaxWidth(), onClick = pair)
    } else {
        Text(c.name, color = Ez.Ink, style = T.titleMedium)
        Say("${c.host}:${c.port}", T.bodySmall, Ez.Mute)
        Spacer(Modifier.height(14.dp))
        if (sure) {
            Say("Your agent can't use this phone until you pair again.", modifier = Modifier.padding(bottom = 12.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Btn("Unpair", Look.Danger, modifier = Modifier.weight(1f)) { Store.pair(null); Link.reconnect(); sure = false }
                Btn("Cancel", modifier = Modifier.weight(1f)) { sure = false }
            }
        } else {
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Btn("Change", modifier = Modifier.weight(1f), onClick = pair)
                Btn("Unpair", Look.Danger, modifier = Modifier.weight(1f)) { sure = true }
            }
        }
    }
    Section("Phone access")
    Say(if (PhoneService.on) "On. You can turn it off in Android's settings." else "Off. Your agent can't use this phone.")
    Btn("Open settings", modifier = Modifier.padding(top = 14.dp).fillMaxWidth()) { accessibility(context) }
    Section("Battery")
    // You change this in Android's settings, so look again while this screen is open.
    val free by produceState(unrestricted(context)) {
        while (true) {
            kotlinx.coroutines.delay(1_000)
            value = unrestricted(context)
        }
    }
    if (free) {
        Say("Unrestricted. Android lets ezharness run in the background.")
    } else {
        Say("Android may stop ezharness in the background. Open App info, then Battery, and choose Unrestricted.")
        Btn("Open App info", modifier = Modifier.padding(top = 14.dp).fillMaxWidth()) { appInfo(context) }
    }
    Section("About")
    Say("ezharness ${BuildConfig.VERSION_NAME}", T.bodySmall, Ez.Mute)
}

// ───────────────────────────── helpers ─────────────────────────────

private fun clock(context: Context, at: Long): String =
    DateUtils.formatDateTime(context, at, if (DateUtils.isToday(at)) DateUtils.FORMAT_SHOW_TIME else DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_ABBREV_MONTH)

private fun day(context: Context, at: Long): String = when {
    DateUtils.isToday(at) -> "Today"
    DateUtils.isToday(at + DateUtils.DAY_IN_MILLIS) -> "Yesterday"
    else -> DateUtils.formatDateTime(context, at, DateUtils.FORMAT_SHOW_WEEKDAY or DateUtils.FORMAT_SHOW_DATE)
}

private fun unrestricted(context: Context): Boolean =
    context.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(context.packageName)

private fun copy(context: Context, text: String) {
    context.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("ezharness", text))
    // Newer ones say it themselves.
    if (Build.VERSION.SDK_INT < 33) Toast.makeText(context, "Copied", Toast.LENGTH_SHORT).show()
}

private fun appInfo(context: Context) = open(context, Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:${context.packageName}")))

private fun open(context: Context, intent: Intent) {
    try {
        context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    } catch (e: ActivityNotFoundException) {
        context.startActivity(Intent(Settings.ACTION_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }
}

/** Scrolls to ezharness and lights it up, on phones that know how. */
private fun accessibility(context: Context) {
    val me = ComponentName(context, PhoneService::class.java).flattenToString()
    open(context, Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS).putExtra(":settings:fragment_args_key", me).putExtra(":settings:show_fragment_args", android.os.Bundle().apply { putString(":settings:fragment_args_key", me) }))
}
