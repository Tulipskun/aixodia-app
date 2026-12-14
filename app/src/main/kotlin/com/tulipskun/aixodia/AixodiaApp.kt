package com.tulipskun.aixodia

import android.app.Application
import com.tulipskun.aixodia.data.remote.ChatTransport
import com.tulipskun.aixodia.data.remote.ClientToken
import com.tulipskun.aixodia.data.remote.ConnState
import com.tulipskun.aixodia.data.remote.DaemonDiscovery
import com.tulipskun.aixodia.data.remote.DeviceDirectory
import com.tulipskun.aixodia.data.remote.EngineDirectory
import com.tulipskun.aixodia.data.remote.EngineRequests
import com.tulipskun.aixodia.data.remote.HistoryApi
import com.tulipskun.aixodia.data.remote.P2pPolicy
import com.tulipskun.aixodia.data.remote.RoomClient
import com.tulipskun.aixodia.data.remote.RunSocket
import com.tulipskun.aixodia.data.remote.execute
import com.tulipskun.aixodia.readings.EngineReadingsStore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch

class AixodiaApp : Application() {
    lateinit var container: AppContainer
        private set

    override fun onCreate() {
        super.onCreate()
        CrashLog.install(this)
        // The phone's default network can be a VPN that answers no names, so the
        // resolver needs the manager to ask the network underneath it.
        com.tulipskun.aixodia.data.remote.ReachableDns.connectivity =
            getSystemService(android.content.Context.CONNECTIVITY_SERVICE) as android.net.ConnectivityManager
        container = AppContainer(this)
        // Discovery checks the saved Engine and can find its new address on GitHub.
        container.discovery.start()
        // Likewise the charts: an engine card that opens on an empty strip after
        // every restart is a card that forgot what it had already seen.
        container.loadReadings()
    }
}

class AppContainer(app: Application) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    val settings = SettingsStore(app)
    // One app-wide provider: API calls pass the already-issued Engine session.
    // GitHub OAuth stays with sign-in and discovery.
    val clientToken: ClientToken = ClientToken.shared
    // Whether the transport may punch a direct path, per engine: off unless the
    // reader asks for it, and read by the transport at the start of each dial.
    val p2p = P2pPolicy(settings, scope)
    val room = RoomClient(app, p2p::invoke)
    val historyApi = HistoryApi(settings, EngineRequests(room::execute), clientToken)
    val chat: ChatTransport = RunSocket(settings, room, app, clientToken)
    val discovery = DaemonDiscovery(settings, historyApi, chat, scope)
    val engines = EngineDirectory(settings)
    // The phones DroidIME runs on: a list of its own, read from a route of its own.
    val devices = DeviceDirectory(settings)
    // The windows behind the cards' charts. Loaded from disk once, so a restart
    // opens on the same strips instead of an empty one that fills in from now.
    val readings = EngineReadingsStore(settings)

    init {
        scope.launch {
            settings.roomSessionFlow.collect { (base, token) -> room.closeUnless(base, token) }
        }
        // The transport reads the policy once per dial, so a changed answer has
        // to arrive as a new dial: a live room otherwise keeps the transport it
        // was opened with, and the switch would look broken until a restart.
        // Closing is enough of a redial here — the chat transport is what
        // reconnects, exactly as it does after signing in.
        scope.launch {
            combine(settings.p2pDirectFlow, settings.p2pOverridesFlow) { on, per -> on to per }
                .drop(1)
                .collect {
                    if (room.state.value == ConnState.OFFLINE) return@collect
                    room.close()
                    chat.reconnect()
                }
        }
    }

    /** Reads the stored readings without holding up the first screen. */
    fun loadReadings() {
        scope.launch { readings.load() }
    }
}
