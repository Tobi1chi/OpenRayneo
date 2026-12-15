// Copyright 2026 Tobi1chi
// SPDX-License-Identifier: Apache-2.0
package com.openrayneo.android

import android.os.SystemClock
import android.os.Handler
import android.util.Base64
import org.json.JSONArray
import org.json.JSONObject
import java.security.MessageDigest
import java.security.SecureRandom

/** The Android loopback API for PA. Owned by the bridge's main thread. */
internal class PaExtension(
    private val main: Handler,
    private val settings: AppSettings,
    private val changed: () -> Unit,
    private val connected: () -> Boolean,
    private val batteryPercent: () -> Int?,
    private val notifyGlasses: (String, String) -> Unit,
    private val onPaired: () -> Unit,
) {
    private data class PairOffer(val code: String, val expiresAt: Long, var misses: Int = 0)
    private var offer: PairOffer? = null
    private val expireOffer = Runnable { closePairing(); changed() }
    private val random = SecureRandom()

    private val capabilities = mapOf(
        "displayText" to true,
        "notifications" to true,
        "voiceCommands" to false,
        "displaySettings" to false,
        "camera" to false,
    )

    val currentCode get() = offer?.takeIf { it.expiresAt > SystemClock.elapsedRealtime() && it.misses < 5 }?.code
    var isPaired = settings.read().optString("paExtensionToken").isNotBlank()
        private set

    fun openPairing(): String {
        val code = random.nextInt(1_000_000).toString().padStart(6, '0')
        val duration = 5 * 60_000L
        closePairing()
        offer = PairOffer(code, SystemClock.elapsedRealtime() + duration)
        main.postDelayed(expireOffer, duration)
        changed()
        return code
    }

    fun closePairing() {
        main.removeCallbacks(expireOffer)
        offer = null
    }

    fun revoke() {
        closePairing()
        val config = settings.read()
        config.remove("paExtensionToken")
        config.remove("paExtensionPreferences")
        settings.save(config)
        isPaired = false
        changed()
    }

    fun handle(method: String, path: String, authorization: String?, body: JSONObject): Response {
        if (method == "GET" && path == "/v1/pa/discover") {
            return success(JSONObject().put("service", "openrayneo").put("protocol", 1))
        }
        if (method == "POST" && path == "/v1/pa/pair") return pair(body.optString("code"))

        val config = settings.read()
        val token = config.optString("paExtensionToken")
        if (token.isBlank() || authorization == null || !same(authorization, "Bearer $token")) {
            return error(401, "invalid-token")
        }
        val preferences = config.optJSONObject("paExtensionPreferences") ?: JSONObject()
        return when {
            method == "DELETE" && path == "/v1/pa/pair" -> {
                revoke()
                success(JSONObject().put("paired", false))
            }
            method == "GET" && path == "/v1/pa/status" -> success(status(preferences))
            method == "PATCH" && path == "/v1/pa/preferences" -> {
                updatePreferences(preferences, body)
                config.put("paExtensionPreferences", preferences)
                settings.save(config)
                changed()
                success(status(preferences))
            }
            method == "POST" && path == "/v1/pa/display" -> deliver(preferences, body, isNotification = false)
            method == "POST" && path == "/v1/pa/notifications" -> deliver(preferences, body, isNotification = true)
            else -> error(404, "not-found")
        }
    }

    private fun pair(code: String): Response {
        val request = offer?.takeIf { it.expiresAt > SystemClock.elapsedRealtime() }
            ?: return error(403, "invalid-pairing-code")
        if (request.misses >= 5) return error(429, "too-many-attempts")
        if (!same(code, request.code)) {
            request.misses++
            changed()
            return error(403, "invalid-pairing-code")
        }
        val token = Base64.encodeToString(ByteArray(32).also(random::nextBytes),
            Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING)
        val config = settings.read().put("paExtensionToken", token)
        config.remove("paExtensionPreferences")
        settings.save(config)
        isPaired = true
        closePairing()
        changed()
        onPaired()
        return success(JSONObject().put("token", token))
    }

    private fun status(preferences: JSONObject): JSONObject {
        val glassesConnected = connected()
        return JSONObject()
            .put("enabled", preferences.optBoolean("enabled", true))
            .put("glassesConnected", glassesConnected)
            .put("batteryPercent", (if (glassesConnected) batteryPercent() else null) ?: JSONObject.NULL)
            .put("permissions", JSONObject(capabilities.keys.associateWith { isGranted(preferences, it) }))
            .put("capabilities", JSONObject(capabilities))
            .put("tiers", JSONArray(tiers(preferences)))
    }

    private fun updatePreferences(preferences: JSONObject, body: JSONObject) {
        if (body.has("enabled")) preferences.put("enabled", body.getBoolean("enabled"))
        if (body.has("permissions")) {
            val requested = body.getJSONObject("permissions")
            val permissions = preferences.optJSONObject("permissions") ?: JSONObject()
            for ((name, supported) in capabilities) {
                if (requested.has(name)) permissions.put(name, supported && requested.getBoolean(name))
            }
            preferences.put("permissions", permissions)
        }
        if (body.has("tiers")) {
            val values = body.getJSONArray("tiers")
            val selected = (0 until values.length()).map(values::getInt).distinct().sortedDescending()
            require(selected.all { it in 1..4 }) { "档位必须介于 1 和 4" }
            preferences.put("tiers", JSONArray(selected))
        }
    }

    private fun deliver(preferences: JSONObject, body: JSONObject, isNotification: Boolean): Response {
        val capability = if (isNotification) "notifications" else "displayText"
        if (!preferences.optBoolean("enabled", true) || !isGranted(preferences, capability)) {
            return error(403, "permission-denied")
        }
        if (isNotification && body.getInt("tier") !in tiers(preferences)) {
            return error(403, "tier-disabled")
        }
        if (!connected()) return error(409, "glasses-disconnected")
        val text = body.getString("text").trim()
        require(text.isNotEmpty()) { "需要填写文字" }
        val title = body.optString("title", "PA").trim().ifEmpty { "PA" }
        notifyGlasses(title, text)
        return success(JSONObject().put("queued", true).put("visible", "unverified"))
    }

    private fun isGranted(preferences: JSONObject, capability: String): Boolean =
        capabilities[capability] == true && preferences.optJSONObject("permissions")?.optBoolean(capability, true) != false

    private fun tiers(preferences: JSONObject): List<Int> {
        val values = preferences.optJSONArray("tiers") ?: return listOf(4, 3)
        return (0 until values.length()).map(values::getInt)
    }

    private fun same(left: String, right: String) =
        MessageDigest.isEqual(left.toByteArray(Charsets.UTF_8), right.toByteArray(Charsets.UTF_8))

    data class Response(val code: Int, val body: JSONObject)

    private fun success(body: JSONObject) = Response(200, body)
    private fun error(code: Int, reason: String) = Response(code, JSONObject().put("error", reason))
}
