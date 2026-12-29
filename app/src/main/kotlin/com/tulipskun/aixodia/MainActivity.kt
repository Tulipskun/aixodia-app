package com.tulipskun.aixodia

import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import com.tulipskun.aixodia.data.remote.EngineDirectory
import com.tulipskun.aixodia.ui.display.FloatingDebugMenu
import com.tulipskun.aixodia.ui.display.debugSections
import com.tulipskun.aixodia.ui.login.LoginScreen
import com.tulipskun.aixodia.ui.engines.EnginesScreen
import com.tulipskun.aixodia.ui.files.FilesScreen
import com.tulipskun.aixodia.ui.nav.BlankTabPage
import com.tulipskun.aixodia.ui.nav.BottomNavBar
import com.tulipskun.aixodia.ui.nav.Nav
import com.tulipskun.aixodia.ui.nav.Place
import com.tulipskun.aixodia.ui.nav.tabForPosition
import com.tulipskun.aixodia.ui.nav.tabIndex
import com.tulipskun.aixodia.ui.screen.ScreenHost
import com.tulipskun.aixodia.ui.settings.SettingsScreen
import com.tulipskun.aixodia.ui.terminal.TerminalHost
import com.tulipskun.aixodia.ui.theme.AIxodiaTheme
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    /** When the activity left the foreground; 0 before the first pause. */
    private var backgroundedAt = 0L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Edge-to-edge: let Compose handle status/nav bars via WindowInsets.
        // Without this, the system draws bars over the app (content under NavBar).
        //
        // The app is dark in every appearance, so the bars are declared dark
        // rather than following the phone: with the default styles a phone in
        // light mode drew dark status-bar icons on a black bar.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        val c = (application as AixodiaApp).container
        applyDebugSeed(intent)
        setContent {
            AIxodiaTheme {
                Surface(color = MaterialTheme.colorScheme.background,
                    modifier = Modifier.fillMaxSize()) {
                    // Whether this phone has a session is the first question the
                    // app asks, and the answer decides whether there is an app at
                    // all. The sign-in gate used to live inside the chat, which is
                    // only reachable by opening an engine from a list that itself
                    // came from the retired gateway — a fresh install could sit on
                    // that list forever with no way to sign in.
                    val signedIn by c.settings.isSignedInFlow
                        .collectAsStateWithLifecycle(initialValue = false)
                    // DataStore answers asynchronously; before it does, neither
                    // answer is true yet. Drawing the gate first would flash a
                    // sign-in page at an owner who is already signed in.
                    var resolved by remember { mutableStateOf(false) }
                    LaunchedEffect(Unit) {
                        c.settings.isSignedInFlow.first()
                        resolved = true
                    }
                    // The engines list is the front door, as it is on the web.
                    // A card is checked before it is opened and becomes the
                    // active engine there; its panes open from that choice.
                    //
                    // Everything above that door is one history, held here and
                    // saved through a rotation: the screen showing is whichever
                    // place is last, and back is one pop. A screen that needs to
                    // catch back for something of its own — a drawer, a menu, a
                    // keyboard — registers its own handler, and because it is
                    // composed below this one it is asked first.
                    val nav = rememberSaveable(saver = Nav.Saver) { Nav() }
                    // The tabs are pages: swipe the content or tap the
                    // bar, both move the same pager, and the bar's top line
                    // indicator follows its fractional position.
                    val pagerState = rememberPagerState(
                        initialPage = nav.current.tabIndex() ?: 0,
                        pageCount = { 5 },
                    )
                    // A tap wins over a swipe still in flight: it records
                    // its target here and animates straight to it, and the
                    // settle sync below stays out of the way until that
                    // animation ends. Guarding the animation on
                    // !isScrollInProgress used to drop such taps entirely,
                    // then the swipe settling overwrote the tapped tab.
                    var tapTarget by remember { mutableStateOf<Int?>(null) }
                    val pagerScope = androidx.compose.runtime.rememberCoroutineScope()
                    LaunchedEffect(nav.current) {
                        val index = nav.current.tabIndex()
                        if (index != null && index != pagerState.currentPage &&
                            tapTarget == null
                        ) {
                            pagerState.animateScrollToPage(index)
                        }
                    }
                    LaunchedEffect(pagerState) {
                        snapshotFlow { pagerState.isScrollInProgress to pagerState.currentPage }
                            .collect { (scrolling, page) ->
                                if (com.tulipskun.aixodia.ui.nav.shouldSyncSettledPage(
                                        scrolling, tapTarget,
                                    )
                                ) {
                                    val place = tabForPosition(page.toFloat())
                                    if (nav.current.tabIndex() != null && nav.current != place) {
                                        nav.selectTab(place)
                                    }
                                }
                            }
                    }
                    BackHandler(enabled = nav.canGoBack) { nav.back() }
                    // Settings stays reachable from the gate: an owner whose
                    // sign-in cannot succeed still has to be able to read the
                    // engine's address and version. Every other place waits for
                    // a session, because they all dial the engine.
                    if (!resolved) {
                        Box(Modifier.fillMaxSize()) {}
                    } else if (!signedIn && nav.current != Place.Settings) {
                        LoginScreen(
                            onSignedIn = { c.chat.reconnect() },
                            onOpenSettings = { nav.open(Place.Settings) },
                        )
                    } else Column(Modifier.fillMaxSize()) {
                      Box(Modifier.weight(1f)) {
                      if (signedIn && nav.current.tabIndex() != null) {
                        // The tabs are pages: swipe horizontally to change
                        // tab, tap the bar to jump; the indicator follows.
                        HorizontalPager(state = pagerState, modifier = Modifier.fillMaxSize()) { page ->
                          if (page in 1..3) {
                            BlankTabPage(listOf("Terminal", "Screen", "File")[page - 1])
                          } else if (page == 0) {
                            EnginesScreen(
                                engines = c.engines,
                                settings = c.settings,
                                readings = c.readings,
                                history = c.historyApi,
                                onOpen = { _, _, place -> nav.open(place) },
                                onRefresh = c.discovery::refreshNow,
                                directChannels = c.room.directChannels,
                            )
                          } else {
                            SettingsScreen(
                                settings = c.settings,
                                history = c.historyApi,
                                socket = c.chat,
                                onBack = { nav.back() },
                                discovery = c.discovery,
                                engines = c.engines,
                                topLevel = true,
                            )
                          }
                        }
                      } else {
                      // A pane opened from a card (or Settings from the
                      // sign-in gate) fades in; back is its way out.
                      AnimatedContent(
                        targetState = nav.current,
                        transitionSpec = { fadeIn(tween(200)) togetherWith fadeOut(tween(200)) },
                        label = "paneContent",
                      ) { place ->
                      when (place) {
                        Place.Terminal -> TerminalHost(
                            settings = c.settings,
                            history = c.historyApi,
                            room = c.room,
                            clientToken = c.clientToken,
                            onLeave = { nav.back() },
                        )
                        Place.Screen -> ScreenHost(
                            settings = c.settings,
                            room = c.room,
                            clientToken = c.clientToken,
                            history = c.historyApi,
                            onLeave = { nav.back() },
                        )
                        Place.Files -> FilesScreen(
                            settings = c.settings,
                            room = c.room,
                            clientToken = c.clientToken,
                            onBack = { nav.back() },
                        )
                        Place.Settings -> SettingsScreen(
                            settings = c.settings,
                            history = c.historyApi,
                            socket = c.chat,
                            onBack = { nav.back() },
                            discovery = c.discovery,
                            engines = c.engines,
                            topLevel = signedIn,
                        )
                        Place.Engines -> Box(Modifier.fillMaxSize()) {}
                        Place.TerminalTab -> BlankTabPage("Terminal")
                        Place.ScreenTab -> BlankTabPage("Screen")
                        Place.FileTab -> BlankTabPage("File")
                      }
                      }
                      }
                      }
                      // The top-level tabs carry the bottom bar; a pane
                      // of one engine does not — it is a place opened from a
                      // card, and back is its way out.
                      if (signedIn && nav.current.tabIndex() != null) {
                          BottomNavBar(
                              current = nav.current,
                              onSelect = { place ->
                                  nav.selectTab(place)
                                  place.tabIndex()?.let { index ->
                                      tapTarget = index
                                      pagerScope.launch {
                                          try {
                                              pagerState.animateScrollToPage(index)
                                          } finally {
                                              if (tapTarget == index) tapTarget = null
                                          }
                                      }
                                  }
                              },
                              position = pagerState.currentPage + pagerState.currentPageOffsetFraction,
                          )
                      }
                    }
                    if (resolved) {
                        val roomState by c.room.state.collectAsStateWithLifecycle(initialValue = c.room.state.value)
                        if (roomState == com.tulipskun.aixodia.data.remote.ConnState.OCCUPIED) {
                            val scope = androidx.compose.runtime.rememberCoroutineScope()
                            androidx.compose.material3.AlertDialog(
                                onDismissRequest = {},
                                title = { androidx.compose.material3.Text("Engine กำลังถูกใช้งานอยู่") },
                                text = {
                                    androidx.compose.material3.Text(
                                        "เครื่องอื่นถือ session ของ engine นี้อยู่ ถ้าเข้าแทน เครื่องนั้นจะถูกตัดการเชื่อมต่อ",
                                    )
                                },
                                confirmButton = {
                                    androidx.compose.material3.TextButton(onClick = {
                                        scope.launch {
                                            val (base, token) = c.settings.roomSessionFlow.first()
                                            runCatching { c.room.takeOver(base, token) }
                                        }
                                    }) { androidx.compose.material3.Text("เข้าแทน") }
                                },
                                dismissButton = {
                                    androidx.compose.material3.TextButton(onClick = {
                                        c.room.stayOffline()
                                    }) { androidx.compose.material3.Text("ยกเลิก") }
                                },
                            )
                        }
                        val debugOn by c.settings.debugModeFlow
                            .collectAsStateWithLifecycle(initialValue = true)
                        if (debugOn) {
                            val report by c.discovery.fetchReport
                                .collectAsStateWithLifecycle(initialValue = null)
                            val directNow by c.room.directChannels
                                .collectAsStateWithLifecycle(initialValue = emptySet())
                            val iceNow by c.room.iceStates
                                .collectAsStateWithLifecycle(initialValue = emptyMap())
                            val snapshots = remember(c.engines) { c.engines.observeSnapshot() }
                            val engineSnap by snapshots.collectAsStateWithLifecycle(
                                EngineDirectory.Snapshot(emptyList(), "", 0),
                            )
                            val healthRtts by c.engines.healthRttMs
                                .collectAsStateWithLifecycle(initialValue = emptyMap())
                            val bridgeNow by c.room.bridgeState
                                .collectAsStateWithLifecycle(initialValue = "starting…")
                            val punchNow by c.room.punchTimes
                                .collectAsStateWithLifecycle(initialValue = emptyMap())
                            FloatingDebugMenu(
                                sections = debugSections(
                                    report = report,
                                    directChannels = directNow,
                                    iceStates = iceNow,
                                    punchTimes = punchNow,
                                    engines = engineSnap.engines,
                                    healthRttMs = healthRtts,
                                    bridgeState = bridgeNow,
                                ),
                                onRefreshAgain = { c.discovery.refreshNow() },
                            )
                        }
                    }
                }
            }
        }
    }

    /**
     * A stream that died while the app was in the background must not have to
     * wait for a timeout to be noticed: coming back to the foreground is
     * exactly when the connection is likely stale, so an offline one is
     * re-established at once.
     */
    override fun onPause() {
        backgroundedAt = SystemClock.elapsedRealtime()
        super.onPause()
    }

    override fun onResume() {
        super.onResume()
        val c = (application as AixodiaApp).container
        val away = if (backgroundedAt > 0L) {
            SystemClock.elapsedRealtime() - backgroundedAt
        } else {
            0L
        }
        backgroundedAt = 0L
        // Reconnect wakes any waiting reader and reuses the room if it is still up.
        if (c.chat.state.value != com.tulipskun.aixodia.data.remote.ConnState.ONLINE || away >= 30_000L) {
            c.chat.reconnect()
            c.discovery.checkNow()
        }
    }

    /**
     * Debug-only seeding so a device (or emulator) can be configured for a test
     * without hand-typing on a phone:
     *
     *   adb shell am start -n com.tulipskun.aixodia/.MainActivity \
     *     --es aixodia.address https://your-engine.example \
     *     --es aixodia.session work-1
     *
     * It is compiled out of release builds: BuildConfig.DEBUG is false there,
     * so a shipped APK has no way to receive connection values this way, and
     * nothing is ever baked into the binary.
     */
    private fun applyDebugSeed(intent: Intent?) {
        if (!BuildConfig.DEBUG || intent == null) return
        val address = intent.getStringExtra("aixodia.address").orEmpty()
        val session = intent.getStringExtra("aixodia.session").orEmpty()
        if (address.isBlank()) return
        val settings = (application as AixodiaApp).container.settings
        lifecycleScope.launch {
            if (address.isNotBlank()) settings.saveDaemon(address)
            if (session.isNotBlank()) settings.saveSession(session)
            // Clear the extras so a configuration change does not re-apply them.
            intent.removeExtra("aixodia.address")
            intent.removeExtra("aixodia.session")
        }
    }
}
