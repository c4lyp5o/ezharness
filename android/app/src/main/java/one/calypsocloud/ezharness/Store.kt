package one.calypsocloud.ezharness

import android.app.Application
import android.content.Context
import android.content.SharedPreferences
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.io.File
import java.util.concurrent.Executors
import org.json.JSONArray
import org.json.JSONObject

class App : Application() {
    override fun onCreate() {
        super.onCreate()
        Store.open(this)
    }
}

/** The computer this phone is paired with. */
data class Computer(val host: String, val port: Int, val name: String, val finger: String, val token: String)

/** Something the agent did, or tried. */
data class Did(val at: Long, val app: String, val what: String, val ok: Boolean)

/** What the app remembers. The screens follow it by themselves. */
object Store {
    private const val KEEP = 300
    private lateinit var prefs: SharedPreferences
    private lateinit var file: File
    private val disk = Executors.newSingleThreadExecutor()

    var computer by mutableStateOf<Computer?>(null)
        private set
    var paused by mutableStateOf(false)
        private set
    var light by mutableStateOf(false)
        private set
    var askFinal by mutableStateOf(true)
        private set
    /** Full access in ezharness counts here too: the agent doesn't ask. */
    var followFull by mutableStateOf(false)
        private set
    val access = mutableStateMapOf<String, Access>()
    val log = mutableStateListOf<Did>()

    fun open(context: Context) {
        prefs = context.getSharedPreferences("ez", Context.MODE_PRIVATE)
        file = File(context.filesDir, "activity.json")
        prefs.getString("token", null)?.let {
            computer = Computer(prefs.getString("host", "")!!, prefs.getInt("port", Link.PORT), prefs.getString("name", "")!!, prefs.getString("finger", "")!!, it)
        }
        paused = prefs.getBoolean("paused", false)
        light = prefs.getBoolean("light", false)
        askFinal = prefs.getBoolean("askFinal", true)
        followFull = prefs.getBoolean("followFull", false)
        for ((k, v) in prefs.all) {
            if (k.startsWith("app:")) Access.entries.find { it.name == v }?.let { access[k.removePrefix("app:")] = it }
        }
        runCatching {
            val saved = JSONArray(file.readText())
            for (i in 0 until saved.length()) saved.getJSONObject(i).run { log += Did(getLong("at"), getString("app"), getString("what"), getBoolean("ok")) }
        }
    }

    fun pair(c: Computer?) {
        computer = c
        prefs.edit().apply {
            if (c == null) {
                listOf("host", "port", "name", "finger", "token").forEach(::remove)
            } else {
                putString("host", c.host).putInt("port", c.port).putString("name", c.name).putString("finger", c.finger).putString("token", c.token)
            }
        }.apply()
    }

    fun pause(on: Boolean) {
        paused = on
        prefs.edit().putBoolean("paused", on).apply()
    }

    fun useLight(on: Boolean) {
        light = on
        prefs.edit().putBoolean("light", on).apply()
    }

    fun askBeforeFinal(on: Boolean) {
        askFinal = on
        prefs.edit().putBoolean("askFinal", on).apply()
    }

    fun follow(on: Boolean) {
        followFull = on
        prefs.edit().putBoolean("followFull", on).apply()
    }

    fun allow(app: String, to: Access) {
        prefs.edit().apply {
            if (to == Access.Ask) {
                access.remove(app)
                remove("app:$app")
            } else {
                access[app] = to
                putString("app:$app", to.name)
            }
        }.apply()
    }

    /** On the main thread, like everything else that changes the list. */
    fun did(app: String, what: String, ok: Boolean) {
        log.add(0, Did(System.currentTimeMillis(), app, what, ok))
        while (log.size > KEEP) log.removeAt(log.lastIndex)
        save()
    }

    fun clearLog() {
        log.clear()
        save()
    }

    private fun save() {
        val now = log.toList()
        disk.execute {
            val all = JSONArray()
            for (d in now) all.put(JSONObject().put("at", d.at).put("app", d.app).put("what", d.what).put("ok", d.ok))
            runCatching { file.writeText(all.toString()) }
        }
    }
}
