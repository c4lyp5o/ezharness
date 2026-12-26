package one.calypsocloud.ezharness

import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.LaunchedEffect
import one.calypsocloud.ezharness.ui.EzTheme
import one.calypsocloud.ezharness.ui.Root

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            // The bars' icons follow the theme you chose here, not the phone's.
            LaunchedEffect(Store.light) {
                val bar = if (Store.light) SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT) else SystemBarStyle.dark(Color.TRANSPARENT)
                enableEdgeToEdge(bar, bar)
            }
            EzTheme { Root() }
        }
    }

    override fun onResume() {
        super.onResume()
        Link.poke()
        PhoneService.hidePill()
    }
}
