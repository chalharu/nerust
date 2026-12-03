package io.github.chalharu.nerust

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.util.Log
import android.view.InputDevice
import android.view.Surface as AndroidSurface
import kotlin.math.roundToInt

internal fun screenRelativeAcceleration(
    x: Float,
    y: Float,
    rotation: Int,
): FloatArray {
    val (screenX, screenY) =
        when (rotation) {
            AndroidSurface.ROTATION_0 -> x to y
            AndroidSurface.ROTATION_90 -> -y to x
            AndroidSurface.ROTATION_180 -> -x to -y
            AndroidSurface.ROTATION_270 -> y to -x
            else -> x to y
        }
    return floatArrayOf(
        screenX / SensorManager.GRAVITY_EARTH,
        -screenY / SensorManager.GRAVITY_EARTH,
    )
}

/** Quantize one acceleration sample to 0.01g and clamp to the schema
 * accel range: motion events fire at sensor rate and the bridge is JNI
 * per sample, so sub-quantum repeats never cross. Rounding (not
 * truncation) keeps positive and negative tilts symmetric. Pure math,
 * JVM-tested. */
internal fun quantizeAcceleration(value: Float): Float =
    ((value * 100).roundToInt() / 100f).coerceIn(-CARTRIDGE_ACCEL_MAX_G, CARTRIDGE_ACCEL_MAX_G)

/** Cartridge motion sensor + rumble routing. Owns registration and vibrator selection. */
class SensorController(
    private val activity: MainActivity,
) : SensorEventListener {
    private lateinit var sensorManager: SensorManager
    private var accelerometer: Sensor? = null
    var activityResumed = false
    var windowHasFocus = false
    @Volatile var motionEnabled = false
    private var sensorRegistered = false
    @Volatile var rumbleEnabled = false
    var rumbleStrengthPercent = 100
    var rumbleTarget = "auto"
    var rumbleIntensity = 0
    var lastControllerDeviceId: Int? = null
    private var activeRumbleVibrator: Vibrator? = null
    private var activeRumbleAmplitude = 0

    fun onCreate() {
        sensorManager = activity.getSystemService(Context.SENSOR_SERVICE) as SensorManager
        accelerometer = sensorManager.getDefaultSensor(Sensor.TYPE_ACCELEROMETER)
    }

    fun onResume() {
        activityResumed = true
        updateMotionRegistration()
        applyRumble()
    }

    fun onWindowFocusChanged(hasFocus: Boolean) {
        windowHasFocus = hasFocus
        refreshPeripherals()
    }

    /** Re-evaluate motion/rumble gating against current focus. Called
     * after every transition that can move key focus without touching
     * the activity callback: capture popup show/dismiss and its focus
     * transfers (drawer open/close included). Idempotent: registration
     * and vibrator engage skip unchanged states. */
    fun refreshPeripherals() {
        updateMotionRegistration()
        if (hasInputFocus()) {
            applyRumble()
        } else {
            cancelRumble()
        }
    }

    fun onPause() {
        activityResumed = false
        stretchHandler.removeCallbacks(stretchCancel)
        stretchPosted = false
        updateMotionRegistration()
        cancelRumble()
    }

    fun onDestroy() {
        onPause()
        sensorRegistered = false
        accelerometer = null
    }

    fun configure(
        motionEnabled: Boolean,
        rumbleEnabled: Boolean,
        rumbleStrengthPercent: Int,
        rumbleTarget: String,
    ) {
        this.motionEnabled = motionEnabled
        this.rumbleEnabled = rumbleEnabled
        this.rumbleStrengthPercent = rumbleStrengthPercent.coerceIn(0, 100)
        this.rumbleTarget =
            when (rumbleTarget) {
                "handset", "controller" -> rumbleTarget
                else -> "auto"
            }
        Log.i(
            TAG,
            "configure motion=$motionEnabled rumble=$rumbleEnabled " +
                "strength=$rumbleStrengthPercent target=$rumbleTarget " +
                "resumed=$activityResumed focus=$windowHasFocus interactive=${hasInputFocus()}",
        )
        updateMotionRegistration()
        applyRumble()
    }

    fun setIntensity(intensity: Int) {
        rumbleIntensity = intensity.coerceIn(0, 255)
        applyRumble()
    }

    /** Edge-only rumble engage: per-axis motion calls this at sensor
     * rate, but the vibrator lookup (`getDevice` + `hasVibrator`) must
     * not run per sample. An active rumble already converged, so only
     * the silent-to-engaged edge re-evaluates. */
    fun noteControllerInput() {
        if (activeRumbleVibrator == null) applyRumble()
    }

    fun noteControllerRemoved(deviceId: Int) {
        if (lastControllerDeviceId == deviceId) {
            cancelRumble()
            lastControllerDeviceId = null
            applyRumble()
        }
    }

    private fun updateMotionRegistration() {
        if (!::sensorManager.isInitialized) return
        val shouldRegister =
            activityResumed && hasInputFocus() && motionEnabled && accelerometer != null
        if (shouldRegister == sensorRegistered) return
        if (shouldRegister) {
            sensorRegistered =
                sensorManager.registerListener(
                    this,
                    accelerometer,
                    SensorManager.SENSOR_DELAY_GAME,
                )
            Log.i(TAG, "accelerometer registered=$sensorRegistered")
            if (!sensorRegistered) activity.forwardCartridgeAcceleration(0f, 0f)
        } else {
            sensorManager.unregisterListener(this)
            sensorRegistered = false
            Log.i(
                TAG,
                "accelerometer unregistered " +
                    "resumed=$activityResumed focus=$windowHasFocus " +
                    "motion=$motionEnabled sensor=${accelerometer != null}",
            )
            activity.forwardCartridgeAcceleration(0f, 0f)
            // Drop the quantize cache: the next registration's first
            // sample must cross even if the device never moved.
            lastAccelX = Float.NaN
            lastAccelY = Float.NaN
        }
    }

    /** Last forwarded acceleration, quantized to 0.01g and clamped to the
     * schema accel range: motion events fire at sensor rate and the bridge
     * is JNI per sample, so sub-quantum repeats never cross. Rust treats
     * small deltas as-is; this gate only saves crossings. */
    private var lastAccelX = Float.NaN
    private var lastAccelY = Float.NaN

    @Suppress("DEPRECATION")
    override fun onSensorChanged(event: SensorEvent) {
        if (event.sensor.type != Sensor.TYPE_ACCELEROMETER || !sensorRegistered) return
        val sample =
            screenRelativeAcceleration(
                event.values[0],
                event.values[1],
                activity.windowManager.defaultDisplay.rotation,
            )
        val qx = quantizeAcceleration(sample[0])
        val qy = quantizeAcceleration(sample[1])
        if (qx == lastAccelX && qy == lastAccelY) return
        if (lastAccelX.isNaN()) {
            Log.i(TAG, "accelerometer streaming first=($qx, $qy)")
        }
        lastAccelX = qx
        lastAccelY = qy
        activity.forwardCartridgeAcceleration(qx, qy)
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) = Unit

    private fun applyRumble() {
        val scaledIntensity =
            rumbleIntensity * rumbleStrengthPercent / 100
        val (vibrator, source) =
            if (activityResumed && hasInputFocus() && rumbleEnabled && scaledIntensity > 0) {
                selectVibrator()
            } else {
                null to "off"
            }
        if (vibrator == null || !vibrator.hasVibrator()) {
            stretchHandler.removeCallbacks(stretchCancel)
            stretchPosted = false
            cancelRumble()
            return
        }
        if (scaledIntensity == 0) {
            // Stretch sub-perceptual pulses: phone motors need spin-up
            // time a 30 ms game tick never gives them, so an engaged
            // rumble holds for at least MIN_ON_MS instead of stopping
            // the instant the bit clears. Gamepad motors render the raw
            // edges; this only lengthens what a handset would drop.
            if (activeRumbleVibrator != null && !stretchPosted &&
                SystemClock.uptimeMillis() < stretchUntil
            ) {
                stretchPosted = true
                stretchHandler.postDelayed(
                    stretchCancel,
                    stretchUntil - SystemClock.uptimeMillis(),
                )
                return
            }
            cancelRumble()
            return
        }
        val amplitude =
            if (vibrator.hasAmplitudeControl()) {
                scaledIntensity.coerceIn(1, 255)
            } else {
                VibrationEffect.DEFAULT_AMPLITUDE
            }
        if (activeRumbleVibrator === vibrator && activeRumbleAmplitude == amplitude) return
        stretchHandler.removeCallbacks(stretchCancel)
        stretchPosted = false
        cancelRumble()
        if (Log.isLoggable(TAG, Log.DEBUG)) {
            Log.d(TAG, "rumble engage amplitude=$amplitude target=$rumbleTarget via=$source")
        }
        try {
            vibrator.vibrate(
                VibrationEffect.createWaveform(
                    longArrayOf(1_000L),
                    intArrayOf(amplitude),
                    0,
                ),
            )
        } catch (error: Exception) {
            Log.w(TAG, "rumble vibrate failed via=$source", error)
            return
        }
        activeRumbleVibrator = vibrator
        activeRumbleAmplitude = amplitude
        stretchUntil = SystemClock.uptimeMillis() + MIN_ON_MS
    }

    private fun cancelRumble() {
        activeRumbleVibrator?.cancel()
        activeRumbleVibrator = null
        activeRumbleAmplitude = 0
    }

    private fun selectVibrator(): Pair<Vibrator?, String> =
        when (rumbleTarget) {
            "handset" -> handsetVibrator() to "handset"
            "controller" -> controllerVibrator() to "controller"
            else -> controllerVibrator()?.let { it to "controller" } ?: (handsetVibrator() to "handset")
        }

    @Suppress("DEPRECATION")
    private fun handsetVibrator(): Vibrator =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            activity.getSystemService(VibratorManager::class.java).defaultVibrator
        } else {
            activity.getSystemService(Context.VIBRATOR_SERVICE) as Vibrator
        }

    @Suppress("DEPRECATION")
    private fun controllerVibrator(): Vibrator? {
        val deviceId = lastControllerDeviceId
        if (deviceId == null) {
            if (Log.isLoggable(TAG, Log.DEBUG)) {
                Log.d(TAG, "controller vibrator: no controller device id seen yet")
            }
            return null
        }
        val device = InputDevice.getDevice(deviceId)
        if (device == null) {
            if (Log.isLoggable(TAG, Log.DEBUG)) {
                Log.d(TAG, "controller vibrator: device gone")
            }
            return null
        }
        val vibrator =
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                device.vibratorManager.defaultVibrator
            } else {
                device.vibrator
            }
        if (!vibrator.hasVibrator()) {
            if (Log.isLoggable(TAG, Log.DEBUG)) {
                Log.d(TAG, "controller vibrator: device reports no vibrator")
            }
            return null
        }
        return vibrator
    }

    /**
     * App-level interactivity for motion/rumble gating: the activity
     * window holds key focus in touch play, while the invisible
     * gamepad-input capture window holds it whenever a pad is
     * connected (the activity window is deliberately unfocusable
     * then). Either counts; backgrounding clears both via onPause.
     */
    private fun hasInputFocus(): Boolean =
        windowHasFocus || activity.chromeManager.isGamepadInputFocused()

    /** Minimum on-time for one rumble engagement. */
    private var stretchUntil: Long = 0
    private var stretchPosted: Boolean = false
    private val stretchHandler = Handler(Looper.getMainLooper())
    private val stretchCancel =
        Runnable {
            stretchPosted = false
            applyRumble()
        }

    companion object {
        private const val TAG = "SensorController"
        private const val MIN_ON_MS = 120L
    }
}
