package org.ropensource.rift

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import android.text.InputType
import android.view.GestureDetector
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import org.ropensource.rift.core.Phase
import org.ropensource.rift.core.TerminalFrame
import kotlin.math.roundToInt

/** A native VT grid. Input is sent to the remote PTY without a local echo or shell. */
internal class TerminalView(context: Context, private val model: SessionModel) : View(context) {
    private val density = resources.displayMetrics.density
    private val text = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        typeface = Typeface.MONOSPACE
        textSize = 13f * density
        isSubpixelText = true
    }
    private val block = Paint()
    private val padding = 10f * density
    private val cell = text.measureText("M")
    private val line = (18f * density).roundToInt().toFloat()
    private val base = (line - text.ascent() - text.descent()) / 2
    private val ime = context.getSystemService(InputMethodManager::class.java)
    private var pendingComposition = ""
    private var delta = 0f
    private val gesture = GestureDetector(context, object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(e: MotionEvent): Boolean { delta = 0f; return true }
        override fun onSingleTapUp(e: MotionEvent): Boolean { performClick(); return true }
        override fun onScroll(e: MotionEvent?, e2: MotionEvent, x: Float, y: Float): Boolean {
            delta -= y / line
            val lines = delta.toInt()
            if (lines != 0) {
                model.send { it.scroll(lines) }
                delta -= lines
            }
            return true
        }
    })
    var screen: TerminalFrame? = null
        set(value) {
            if (value?.revision == field?.revision) return
            val ready = field?.phase != Phase.CONNECTED && value?.phase == Phase.CONNECTED
            field = value
            if (ready) post { showKeyboard() }
            invalidate()
        }
    init {
        defaultFocusHighlightEnabled = false
        isFocusable = true
        isFocusableInTouchMode = true
        importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        contentDescription = "SSH 终端，轻触输入，上下滑动查看输出"
    }

    private val fitGrid = Runnable {
        if (width > 0 && height > 0) model.session?.resize(
            ((width - 2 * padding) / cell).toInt().coerceIn(10, 500).toUShort(),
            ((height - 2 * padding) / line).toInt().coerceIn(4, 200).toUShort())
    }
    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        // Coalesce insets from an animated keyboard into a single PTY resize.
        removeCallbacks(fitGrid)
        if (screen?.phase == Phase.CONNECTED) postDelayed(fitGrid, 95) else fitGrid.run()
    }
    override fun onDetachedFromWindow() {
        removeCallbacks(fitGrid)
        super.onDetachedFromWindow()
    }
    override fun onDraw(canvas: Canvas) {
        canvas.clipRect(0, 0, width, height)
        canvas.drawColor(0xff131419.toInt())
        val frame = screen ?: return
        for (run in frame.spans) {
            val x = padding + run.col.toInt() * cell
            val y = padding + run.row.toInt() * line
            block.color = run.paper or (0xff shl 24)
            if (run.paper != 0x131419) canvas.drawRect(x, y, x + cell * run.width.toInt(), y + line, block)
            text.color = run.ink or (0xff shl 24)
            text.isFakeBoldText = run.bold
            text.isUnderlineText = run.underline
            text.textSkewX = if (run.italic) -0.16f else 0f
            canvas.drawText(run.text, x, y + base, text)
        }
        val x = padding + frame.cursorCol.toInt() * cell
        val y = padding + frame.cursorRow.toInt() * line
        if (frame.cursorVisible) {
            block.color = 0xffb1b6ff.toInt()
            canvas.drawRect(x, y + density, x + 1.6f * density, y + line - density, block)
        }
        if (pendingComposition.isNotEmpty()) {
            text.textSkewX = 0f
            text.color = 0xffced2ff.toInt()
            text.isUnderlineText = true
            canvas.drawText(pendingComposition, x, y + base, text)
        }
    }

    override fun onTouchEvent(event: MotionEvent): Boolean = gesture.onTouchEvent(event)
    override fun performClick(): Boolean { super.performClick(); showKeyboard(); return true }
    fun showKeyboard() {
        if (screen?.phase == Phase.CONNECTED && requestFocus()) ime.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
    }
    override fun onCheckIsTextEditor() = true
    override fun onCreateInputConnection(info: EditorInfo): BaseInputConnection {
        info.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        info.imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        info.initialSelStart = 0
        info.initialSelEnd = 0
        return object : BaseInputConnection(this, true) {
            override fun setComposingText(value: CharSequence?, newCursorPosition: Int): Boolean {
                pendingComposition = value?.toString().orEmpty()
                invalidate()
                return true
            }
            override fun finishComposingText(): Boolean {
                if (pendingComposition.isNotEmpty()) commitText(pendingComposition, 1)
                return true
            }
            override fun commitText(value: CharSequence?, newCursorPosition: Int): Boolean {
                pendingComposition = ""
                val s = value?.toString().orEmpty()
                if (s == "\n") model.send { it.key("enter") }
                else if (s.length > 1 && s.contains('\n')) model.send { it.paste(s) }
                else if (s.isNotEmpty()) model.submit(s)
                invalidate()
                return true
            }
            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                if (beforeLength > 0) model.submit("\u007f".repeat(beforeLength.coerceAtMost(128)))
                if (afterLength > 0) model.submit("\u001b[3~".repeat(afterLength.coerceAtMost(128)))
                return true
            }
            override fun performEditorAction(actionCode: Int): Boolean { model.send { it.key("enter") }; return true }
            override fun sendKeyEvent(event: KeyEvent): Boolean =
                event.action != KeyEvent.ACTION_DOWN || onKeyDown(event.keyCode, event)
        }
    }
    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        val special = when (keyCode) {
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> "enter"
            KeyEvent.KEYCODE_DEL -> "backspace"
            KeyEvent.KEYCODE_FORWARD_DEL -> "delete"
            KeyEvent.KEYCODE_TAB -> "tab"
            KeyEvent.KEYCODE_ESCAPE -> "esc"
            KeyEvent.KEYCODE_DPAD_UP -> "up"
            KeyEvent.KEYCODE_DPAD_DOWN -> "down"
            KeyEvent.KEYCODE_DPAD_LEFT -> "left"
            KeyEvent.KEYCODE_DPAD_RIGHT -> "right"
            KeyEvent.KEYCODE_MOVE_HOME -> "home"
            KeyEvent.KEYCODE_MOVE_END -> "end"
            else -> null
        }
        if (special != null) { model.send { it.key(special) }; return true }
        if (event.isCtrlPressed && keyCode in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z) {
            model.submit((keyCode - KeyEvent.KEYCODE_A + 1).toChar().toString())
            return true
        }
        if (event.unicodeChar > 0 && !event.isMetaPressed) {
            model.submit(String(Character.toChars(event.unicodeChar)))
            return true
        }
        return super.onKeyDown(keyCode, event)
    }
}
