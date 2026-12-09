package tech.abhashchakraborty.legato.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import tech.abhashchakraborty.legato.BuildConfig
import tech.abhashchakraborty.legato.Legato

/**
 * What changed in each version, newest first. Add an entry with every
 * release; the sheet shows the one for the version just installed, once.
 */
val RELEASE_NOTES: Map<String, List<String>> = linkedMapOf(
    "0.4.2" to listOf(
        "A transform's result fits the app you're typing in: *bold* in WhatsApp, **bold** in Telegram, Markdown in Mattermost and Discord, plain text in an email.",
        "Transforms know whether you're writing an email, a chat message or a document, and shape the text for it.",
        "Undo after deleting a dictation brings it back where it was, with the time it had.",
        "The QR scanner can scan again after you cancel or a code doesn't work.",
        "Sync now becomes Try again when your PC isn't connected, and reaches for it again.",
        "Settings › About › What's new shows this list whenever you want it.",
        "Problems are said in plain words instead of the error the app got.",
        "Home says Connected next to your PC until something has synced, instead of \"synced just now\".",
        "Your PC's AI keys reach this phone only if you allow it on the PC, which asks when you pair. A phone that had them from before forgets them until you do.",
        "A big batch of changes, such as a few hundred Dictionary words, reaches your other devices in one go instead of stopping partway.",
        "TalkBack and other screen readers name the Add word, Add snippet, New note and Record buttons.",
    ),
    "0.4.1" to listOf(
        "Installing an update no longer turns off the Legato bubble in Accessibility, and no longer stops at a Settings page first on Xiaomi devices.",
        "This one update still came the old way: if the bubble is off, open Legato's App info, choose Allow restricted settings, then turn it on in Accessibility. Settings › Bubble over Gboard shows the way.",
        "Install shows that it's opening Android's installer, so a second tap no longer asks twice, and a newer version waits until this list is closed.",
        "With two devices paired, Home and Notes mark the other one's dictations and memos with a phone instead of a PC.",
        "The synced time next to your PC's name stays current, instead of showing when something last changed before Legato opened.",
        "A Scratchpad note without a title no longer repeats its first line under it in the list.",
    ),
    "0.4.0" to listOf(
        "Legato updates from GitHub Releases: it checks when it opens, Settings › About has the update and a switch, and Android asks you to confirm the install.",
        "A dictation that fails (no PC, no model, a dropped link) keeps its audio in Home with Try again, and goes to your PC on its own once it's back.",
        "A memo that can't be written up is saved anyway with its audio kept. The rest is written up when your PC is back, or from Try again in the memo's menu, and the PC writes the summary again.",
        "Home names the app each dictation went into, instead of Gboard.",
    ),
    "0.3.3" to listOf(
        "The checkmark no longer waits on a slow PC: when it hasn't answered in a couple of seconds, this device's model writes your words up too, and the first text back is typed (Settings › Don't wait for a slow PC).",
        "This device's own model writes up 20–25% sooner, using every core.",
        "What this device writes up gets the same AI cleanup as on your PC, with the AI key your PC shares.",
        "While your words are written up, the bar folds into a small dot with a spinner.",
        "Transform a dictation in Home, a Scratchpad note (or just the selected part) or a note's transcript, from its menu or the bar at the top.",
        "Transforms run on this device with the AI key your PC shares, so they don't depend on the link to the PC.",
        "Legato lets go of its speech model when Android runs short of memory.",
        "A voice memo is written up while you talk, half a minute at a time, so Stop leaves only the last bit. Your PC adds a summary, a title, tags and open actions.",
        "Long-press a memo made on this device to delete it, with Undo. Your PC's notes are deleted on the PC.",
        "A new Scratchpad note opens ready to type, the mic stays above the keyboard, and a note you empty goes away.",
    ),
    "0.2.0" to listOf(
        "What you copy on this phone goes to your PC by itself, not only when you open Legato.",
        "Tap ✕ by mistake and the dictation is kept: Home writes it up, or shows it ready to write up.",
        "The checkmark answers at once: a spinner shows while your words are written up.",
        "Choose whether a dictation keeps listening when the keyboard closes (Settings › Bubble over Gboard).",
        "Your PC is found again within half a minute while you're using the phone.",
        "Setup is a step-by-step guide now; open it again from Settings › About.",
    ),
)

/**
 * Shows the notes of every version since the one last seen, once, after an
 * update; a fresh install just records the version. Returns whether it's
 * showing, so nothing else opens a sheet over it.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun WhatsNew(legato: Legato): Boolean {
    val version = BuildConfig.VERSION_NAME
    var open by remember {
        val seen = legato.prefs.getString(PREF_SEEN, null)
        val setUp = legato.prefs.getBoolean("setup_done", false)
        if (seen == null && !setUp) legato.prefs.edit().putString(PREF_SEEN, version).apply()
        mutableStateOf(seen != version && setUp && RELEASE_NOTES.containsKey(version))
    }
    val since = remember {
        val seen = legato.prefs.getString(PREF_SEEN, null)
        RELEASE_NOTES.filterKeys { v -> seen == null || newer(v, seen) }
    }
    if (!open) return false
    WhatsNewSheet(since, title = "What's new in $version") {
        legato.prefs.edit().putString(PREF_SEEN, version).apply()
        open = false
    }
    return true
}

/** The notes of the installed version, or of the newest one written up. */
fun latestNotes(): Map<String, List<String>> {
    val version = BuildConfig.VERSION_NAME
    val notes = RELEASE_NOTES[version]
    if (notes != null) return mapOf(version to notes)
    return RELEASE_NOTES.entries.firstOrNull()?.let { mapOf(it.key to it.value) } ?: emptyMap()
}

/** A sheet listing what changed, version by version. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun WhatsNewSheet(
    since: Map<String, List<String>>,
    title: String = "What's new in ${since.keys.firstOrNull() ?: BuildConfig.VERSION_NAME}",
    close: () -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = close,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = MaterialTheme.colorScheme.surfaceContainer,
    ) {
        Column(Modifier.padding(horizontal = 24.dp).padding(bottom = 28.dp)) {
            Text(title, style = MaterialTheme.typography.titleLarge)
            Spacer(Modifier.height(8.dp))
            Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())) {
                since.forEach { (v, lines) ->
                    // Several versions at once: each under its number.
                    if (since.size > 1) Text(v, style = MaterialTheme.typography.titleSmall, color = LocalStatus.current.faint, modifier = Modifier.padding(top = 12.dp, bottom = 2.dp))
                    lines.forEach { line ->
                        Row(Modifier.padding(vertical = 6.dp)) {
                            Text("•", color = MaterialTheme.colorScheme.primary)
                            Spacer(Modifier.width(10.dp))
                            Text(line, style = MaterialTheme.typography.bodyLarge)
                        }
                    }
                }
            }
            Spacer(Modifier.height(20.dp))
            Button(onClick = close, modifier = Modifier.fillMaxWidth()) { Text("Got it") }
        }
    }
}

private const val PREF_SEEN = "whats_new_seen"

/** Whether version `a` (like "0.3.0") comes after `b`. */
private fun newer(a: String, b: String): Boolean {
    val x = a.split('.').map { it.toIntOrNull() ?: 0 }
    val y = b.split('.').map { it.toIntOrNull() ?: 0 }
    for (i in 0 until maxOf(x.size, y.size)) {
        val d = x.getOrElse(i) { 0 } - y.getOrElse(i) { 0 }
        if (d != 0) return d > 0
    }
    return false
}
