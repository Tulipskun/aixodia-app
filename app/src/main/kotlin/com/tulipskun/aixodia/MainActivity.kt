package com.tulipskun.aixodia

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.lifecycle.lifecycleScope
import com.tulipskun.aixodia.ui.droidime.DroidimeScreen
import com.tulipskun.aixodia.ui.engine.EngineScreen
import com.tulipskun.aixodia.ui.engines.EnginesScreen
import com.tulipskun.aixodia.ui.nav.Nav
import com.tulipskun.aixodia.ui.nav.Place
import com.tulipskun.aixodia.ui.settings.BackupScreen
import com.tulipskun.aixodia.ui.theme.AIxodiaTheme
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {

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
                    // The engines list is the front door, as it is on the web.
                    // A card is checked before it is opened and becomes the
                    // active engine there; the chat is a screen of that choice.
                    //
                    // Everything above that door is one history, held here and
                    // saved through a rotation: the screen showing is whichever
                    // place is last, and back is one pop. A screen that needs to
                    // catch back for something of its own — a drawer, a menu, a
                    // keyboard — registers its own handler, and because it is
                    // composed below this one it is asked first.
                    val nav = rememberSaveable(saver = Nav.Saver) { Nav() }
                    BackHandler(enabled = nav.canGoBack) { nav.back() }
                    when (nav.current) {
                        Place.Engines -> EnginesScreen(
                            engines = c.engines,
                            readings = c.readings,
                            history = c.historyApi,
                            onOpen = { _, _, place -> nav.open(place) },
                            onOpenSettings = { nav.open(Place.Settings) },
                            onOpenDroidime = { nav.open(Place.Droidime) },
                            onOpenBackup = { nav.open(Place.Backup) },
                        )
                        // The phones DroidIME runs on. A place of its own, so back
                        // from it lands on the engines and the drawer says which of
                        // the two is showing — the console's own two menu entries.
                        // A backup is a control over the machine, not a corner of
                        // one engine's settings: it was the only screen reachable
                        // from Settings alone, one level deeper than the drawers
                        // that reach everything else.
                        Place.Backup -> BackupScreen(
                            history = c.historyApi,
                            onBack = { nav.back() },
                        )
                        Place.Droidime -> DroidimeScreen(
                            devices = c.devices,
                            onOpenEngines = { nav.backTo(Place.Engines) },
                            onOpenSettings = { nav.open(Place.Settings) },
                            onOpenBackup = { nav.open(Place.Backup) },
                        )
                        // Every other place is a pane of one engine, hosted by
                        // EngineScreen: it owns the terminal socket the panes
                        // beside the visible one keep sharing.
                        else -> EngineScreen(
                            settings = c.settings, history = c.historyApi,
                            engines = c.engines, nav = nav,
                        )
                    }
                }
            }
        }
    }

    /**
     * Debug-only seeding so a device (or emulator) can be configured for a test
     * without hand-typing on a phone:
     *
     *   adb shell am start -n com.tulipskun.aixodia/.MainActivity \
     *     --es aixodia.address https://engine.aixodia.dpdns.org
     *
     * It is compiled out of release builds: BuildConfig.DEBUG is false there,
     * so a shipped APK has no way to receive connection values this way, and
     * nothing is ever baked into the binary.
     */
    private fun applyDebugSeed(intent: Intent?) {
        if (!BuildConfig.DEBUG || intent == null) return
        val address = intent.getStringExtra("aixodia.address").orEmpty()
        if (address.isBlank()) return
        val settings = (application as AixodiaApp).container.settings
        lifecycleScope.launch {
            settings.saveDaemon(address)
            // Clear the extra so a configuration change does not re-apply it.
            intent.removeExtra("aixodia.address")
        }
    }
}
