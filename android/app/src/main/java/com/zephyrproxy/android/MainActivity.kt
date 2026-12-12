package com.zephyrproxy.android

import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity

/**
 * Minimal control screen: target package, Start/Stop, live packet log.
 * The log is the interception view — every UDP/TCP flow the VPN relays
 * shows up here before it is forwarded.
 */
class MainActivity : AppCompatActivity() {
    private lateinit var packageField: EditText
    private lateinit var statusView: TextView
    private lateinit var logView: TextView
    private var lastUiUpdateMs = 0L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(32, 32, 32, 32)
        }

        root.addView(TextView(this).apply {
            text = "ZephyrProxy (Android)"
            textSize = 22f
        })

        packageField = EditText(this).apply {
            setText(GROWTOPIA_PACKAGE)
            setSingleLine(true)
        }
        root.addView(packageField)

        statusView = TextView(this).apply { textSize = 14f }
        root.addView(statusView)

        val buttons = LinearLayout(this)
        val startBtn = Button(this).apply { text = "Start VPN" }
        val stopBtn = Button(this).apply { text = "Stop" }
        startBtn.setOnClickListener { onStartClicked() }
        stopBtn.setOnClickListener {
            startService(ZephyrVpnService.stopIntent(this))
            refreshStatus()
        }
        buttons.addView(startBtn, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        buttons.addView(stopBtn, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
        root.addView(buttons)

        val clearBtn = Button(this).apply { text = "Clear log" }
        clearBtn.setOnClickListener {
            PacketLog.clear()
            logView.text = ""
        }
        root.addView(clearBtn)

        logView = TextView(this).apply {
            textSize = 11f
            typeface = android.graphics.Typeface.MONOSPACE
        }
        val scroll = ScrollView(this)
        scroll.addView(logView, ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        root.addView(scroll, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))

        setContentView(root)

        PacketLog.listener = {
            val now = System.currentTimeMillis()
            if (now - lastUiUpdateMs >= 200) {
                lastUiUpdateMs = now
                runOnUiThread {
                    logView.text = PacketLog.snapshot()
                    refreshStatus()
                    scroll.post { scroll.fullScroll(ViewGroup.FOCUS_DOWN) }
                }
            }
        }
        refreshStatus()
    }

    override fun onResume() {
        super.onResume()
        refreshStatus()
        logView.text = PacketLog.snapshot()
    }

    override fun onDestroy() {
        PacketLog.listener = null
        super.onDestroy()
    }

    private fun onStartClicked() {
        val prepare = VpnService.prepare(this)
        if (prepare == null) {
            startVpnService()
        } else {
            startActivityForResult(prepare, PREPARE_CODE)
        }
    }

    @Suppress("DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == PREPARE_CODE) {
            if (resultCode == RESULT_OK) startVpnService()
            else PacketLog.add("VPN permission denied")
        }
    }

    private fun startVpnService() {
        val pkg = packageField.text.toString().trim().ifBlank { null }
        startService(ZephyrVpnService.startIntent(this, pkg))
        refreshStatus()
    }

    private fun refreshStatus() {
        statusView.text = if (ZephyrVpnService.isRunning) "Status: running" else "Status: stopped"
    }

    companion object {
        private const val PREPARE_CODE = 1
        const val GROWTOPIA_PACKAGE = "com.rtsoft.growtopia"
    }
}
