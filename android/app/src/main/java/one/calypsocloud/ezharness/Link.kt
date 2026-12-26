package one.calypsocloud.ezharness

import android.annotation.SuppressLint
import android.os.Build
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.io.BufferedReader
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.Socket
import java.net.SocketTimeoutException
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.Executors
import java.util.concurrent.locks.ReentrantLock
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLSocket
import javax.net.ssl.X509TrustManager
import kotlin.concurrent.thread
import kotlin.concurrent.withLock
import org.json.JSONObject

/** What the phone says back. The picture is a JPEG in base64. */
class Answer(val ok: Boolean, val text: String, val picture: String? = null)

fun ByteArray.hex() = joinToString("") { "%02x".format(it) }

/** Only accepts one certificate. While pairing there's none yet: then it notes the one it saw, and the code proves it. */
@SuppressLint("CustomX509TrustManager")
private class Pin(val want: String?) : X509TrustManager {
    var seen = ""

    override fun checkServerTrusted(chain: Array<out X509Certificate>, type: String?) {
        seen = MessageDigest.getInstance("SHA-256").digest(chain[0].encoded).hex()
        if (want != null && seen != want) throw CertificateException("another computer")
    }

    override fun checkClientTrusted(chain: Array<out X509Certificate>?, type: String?) = throw CertificateException()
    override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
}

/** One JSON message per line. */
private class Line(host: String, port: Int, val pin: Pin) {
    private val socket: SSLSocket
    private val reader: BufferedReader

    init {
        val plain = Socket()
        try {
            plain.connect(InetSocketAddress(host, port), 6_000)
            plain.soTimeout = 15_000
            plain.tcpNoDelay = true
            val tls = SSLContext.getInstance("TLS").apply { init(null, arrayOf(pin), SecureRandom()) }
            socket = tls.socketFactory.createSocket(plain, host, port, true) as SSLSocket
            socket.startHandshake()
            reader = socket.inputStream.bufferedReader()
        } catch (e: Exception) {
            plain.close()
            throw e
        }
    }

    @Synchronized
    fun send(msg: JSONObject) {
        socket.outputStream.write((msg.toString() + "\n").toByteArray())
        socket.outputStream.flush()
    }

    fun read(): JSONObject? = reader.readLine()?.let(::JSONObject)
    fun patience(ms: Int) { socket.soTimeout = ms }
    fun close() = runCatching { socket.close() }
}

/** The connection to the computer. The phone calls it, never the other way around. */
object Link {
    const val PORT = 47821

    sealed interface State {
        data object Off : State
        data object Looking : State
        data class On(val since: Long) : State
        /** The computer removed this phone. */
        data object Forgotten : State
        /** Something else answers at its address. */
        data object Stranger : State
    }

    var state by mutableStateOf<State>(State.Off)
        private set

    private val lock = ReentrantLock()
    private val nudge = lock.newCondition()
    @Volatile private var run = 0
    @Volatile private var line: Line? = null

    /** Stay connected, and hand what the computer asks for to `work`, one thing at a time. */
    fun start(gone: () -> Unit, work: (op: String, args: JSONObject, full: Boolean) -> Answer) {
        stop()
        val me = ++run
        thread(name = "link", isDaemon = true) {
            var wait = 1L
            while (run == me) {
                val c = Store.computer
                if (c == null) {
                    state = State.Off
                    rest(3_600)
                    continue
                }
                val from = System.currentTimeMillis()
                try {
                    if (state !is State.Stranger) state = State.Looking
                    serve(c, me, work)
                } catch (e: Forgotten) {
                    if (run == me) state = State.Forgotten
                    rest(3_600)
                    continue
                } catch (e: Exception) {
                    val stranger = generateSequence<Throwable>(e) { it.cause }.any { it is CertificateException }
                    if (run == me) state = if (stranger) State.Stranger else State.Looking
                }
                gone()
                if (System.currentTimeMillis() - from > 30_000) wait = 1
                if (run == me && rest(wait)) wait = 1 else wait = (wait * 2).coerceAtMost(12)
            }
        }
    }

    fun stop() {
        run++
        line?.close()
        state = State.Off
        poke()
    }

    /** Try again now: the screen came on, or the pairing changed. */
    fun poke() = lock.withLock { nudge.signalAll() }

    fun reconnect() {
        line?.close()
        poke()
    }

    /** True if someone was in a hurry. */
    private fun rest(seconds: Long): Boolean = lock.withLock { nudge.await(seconds, java.util.concurrent.TimeUnit.SECONDS) }

    private class Forgotten : IOException()

    private fun serve(c: Computer, me: Int, work: (String, JSONObject, Boolean) -> Answer) {
        val l = Line(c.host, c.port, Pin(c.finger))
        line = l
        val hands = Executors.newSingleThreadExecutor()
        try {
            l.send(JSONObject().put("token", c.token))
            val hello = l.read() ?: throw IOException("closed")
            if (hello.optBoolean("forgotten")) throw Forgotten()
            if (!hello.optBoolean("ok") || run != me) throw IOException("refused")
            state = State.On(System.currentTimeMillis())
            // Answers to pings keep coming, so silence means the connection is dead.
            l.patience(50_000)
            thread(name = "ping", isDaemon = true) {
                runCatching {
                    while (line === l) {
                        Thread.sleep(20_000)
                        l.send(JSONObject().put("ping", 1))
                    }
                }
            }
            while (true) {
                val msg = l.read() ?: break
                if (!msg.has("op")) continue
                hands.execute {
                    val a = try {
                        work(msg.getString("op"), msg.optJSONObject("args") ?: JSONObject(), msg.optBoolean("full"))
                    } catch (e: Exception) {
                        Answer(false, "the phone couldn't do that: ${e.javaClass.simpleName} ${e.message.orEmpty()}")
                    }
                    runCatching { l.send(JSONObject().put("id", msg.getInt("id")).put("ok", a.ok).put("text", a.text).put("picture", a.picture)) }
                }
            }
        } finally {
            if (line === l) line = null
            l.close()
            hands.shutdown()
        }
    }

    // ───────────────────────────── pairing ─────────────────────────────

    class Refused(message: String) : Exception(message)

    fun proof(code: String, who: String, finger: String, nonce: String): String =
        Mac.getInstance("HmacSHA256").apply { init(SecretKeySpec(code.toByteArray(), "HmacSHA256")) }.doFinal("$who|$finger|$nonce".toByteArray()).hex()

    fun pair(host: String, port: Int, code: String): Computer {
        val pin = Pin(null)
        val l = try {
            Line(host, port, pin)
        } catch (e: IOException) {
            throw Refused("Can't reach $host. Check that phone.py pair is still running, and that both are on the same network.")
        }
        try {
            val nonce = ByteArray(16).also(SecureRandom()::nextBytes).hex()
            l.send(JSONObject().put("pair", Build.MODEL).put("nonce", nonce).put("proof", proof(code, "phone", pin.seen, nonce)))
            val r = l.read() ?: throw Refused("The computer closed the connection.")
            if (!r.optBoolean("ok")) throw Refused(r.optString("text", "The computer refused."))
            // It knows the code too, and saw the same certificate: nobody sits in between.
            if (r.getString("proof") != proof(code, "computer", pin.seen, nonce)) throw Refused("That isn't your computer. It doesn't know the code, so nothing was paired.")
            return Computer(host, port, r.getString("computer"), pin.seen, r.getString("token"))
        } catch (e: IOException) {
            throw Refused("The connection broke. Try again.")
        } finally {
            l.close()
        }
    }

    /** Computers on this network that are pairing now: name and address. */
    fun find(): List<Pair<String, String>> {
        val found = LinkedHashMap<String, String>()
        runCatching {
            DatagramSocket().use { s ->
                s.broadcast = true
                s.soTimeout = 400
                val ask = "ezharness?".toByteArray()
                val where = NetworkInterface.getNetworkInterfaces().toList().filter { it.isUp && !it.isLoopback }
                    .flatMap { it.interfaceAddresses }.mapNotNull { it.broadcast } + InetAddress.getByName("255.255.255.255")
                repeat(3) {
                    for (a in where) runCatching { s.send(DatagramPacket(ask, ask.size, a, PORT)) }
                    val until = System.currentTimeMillis() + 500
                    while (System.currentTimeMillis() < until) {
                        val p = DatagramPacket(ByteArray(512), 512)
                        try {
                            s.receive(p)
                        } catch (e: SocketTimeoutException) {
                            break
                        }
                        runCatching {
                            val r = JSONObject(String(p.data, 0, p.length))
                            found[p.address.hostAddress!!] = r.getString("ezharness").filter { !it.isISOControl() }.take(40)
                        }
                    }
                }
            }
        }
        return found.map { (address, name) -> name to address }
    }
}
