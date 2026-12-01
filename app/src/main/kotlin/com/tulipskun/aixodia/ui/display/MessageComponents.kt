@file:OptIn(androidx.compose.foundation.ExperimentalFoundationApi::class)

package com.tulipskun.aixodia.ui.display

import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.wrapContentWidth
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AutoAwesome
import androidx.compose.material.icons.filled.Bolt
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Download
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.InsertDriveFile
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Schedule
import androidx.compose.material.icons.filled.Send
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material.icons.filled.Upload
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import com.tulipskun.aixodia.R
import com.tulipskun.aixodia.data.model.AttachmentRef
import com.tulipskun.aixodia.data.model.Block
import com.tulipskun.aixodia.data.model.ChatMessage
import com.tulipskun.aixodia.data.model.isAnswer
import com.tulipskun.aixodia.data.model.splitAttachmentNote
import com.tulipskun.aixodia.data.model.ToolStep
import com.tulipskun.aixodia.data.model.freshInputTokens
import com.tulipskun.aixodia.data.model.totalInputTokens
import com.tulipskun.aixodia.ui.chat.MarkdownText
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * The user's own bubble. Evenly rounded, with no tail on the outgoing corner:
 * the bubble is already on the right and already the only blue thing in the
 * thread, so a tail would be a third way of saying the same thing.
 */
/* The console draws a message at a 12 radius with a hairline around it and no
   shadow; the bubble is that shape, so a thread on the phone and a thread on the
   web are built from the same two numbers. */
val UserBubbleShape = RoundedCornerShape(12.dp)
fun formatClock(ts: Long): String =
    SimpleDateFormat("HH:mm", Locale.getDefault()).format(Date(ts))

/**
 * The wall clock a turn wears, on both sides of the conversation.
 *
 * A question wears its clock under the bubble and an answer wears one at the end
 * of its footer, and both are the same reading of the same kind of thing: when
 * this turn landed. They have to be drawn the same way for that to be true. They
 * were not — the question's clock was a step larger and in the body font while
 * the answer's was monospaced, so the two sides looked like two different apps
 * and the question's timestamp read as something other than a time.
 *
 * The figures are monospaced so two clocks stacked in a column line up, and the
 * size is the footer's own, because the footer's line is the tighter of the two
 * and nothing here should make it grow.
 */
@Composable
private fun clockStyle() = MaterialTheme.typography.labelSmall.copy(
    fontSize = 12.sp,
    fontFamily = FontFamily.Monospace,
)

/**
 * The grey a wall clock wears: bright enough to read at a glance, quiet enough
 * to be skipped until it is wanted. The harness draws it at `#7A838F`, which is
 * this tint over the page.
 */
@Composable
private fun clockTint() = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.6f)

/**
 * One message in the thread. A user turn is a bubble on the right, an answer is
 * plain text on the background, a tool step is a monospace card.
 *
 * [onCopy] takes the message rather than closing over it: the thread hands the
 * same action to every row. A per-row lambda is a new instance for a row whose
 * words have not changed, and Compose then rebuilds that row — every streamed
 * token rebuilt the visible page, and the page re-styled its own Markdown twice
 * a second while an answer was writing.
 */
@Composable
fun MessageBlock(
    m: ChatMessage,
    startsAfterUser: Boolean = false,
    onCopy: (ChatMessage) -> Unit = {},
    showFooter: Boolean = false,
    tokenFields: List<TokenField> = TokenField.DEFAULT,
    copyLabel: String = "",
) {
    val mine = m.role == "user"
    val isTool = m.role == "tool_call" || m.role == "tool_result"
    // The engine's display block, when the row has one: it names what this
    // row is — words, a thought, a tool step — and the drawing follows it
    // rather than re-deriving the kind from the role. Rows that predate
    // blocks, and types this app has never seen, take the paths below.
    val block = Block.parse(m.block)
    val toolish = isTool || block?.type == Block.TOOL
    // Cards are spaced by the thread's one gap, not by their own margins. A
    // tool row carries a thought pill and a card as one item, so its inside gap
    // has to match the gap the LazyColumn puts between items; otherwise the
    // thought sits tight on its tool while the next thought floats far below.
    val cardish = toolish || block?.type == Block.REASONING
    val body = m.text.ifBlank { m.toolArgs }
    // The main agent is the conversation itself, so it carries no name; a
    // worker agent or a tool step keeps its badge because it is a separate voice.
    val named = (m.agent.isNotBlank() && m.agent != "main") || isTool
    // No "คุณ" badge: the bubble on the right already says whose turn it is,
    // and a label on every question is noise. The clock is enough.
    val showBadge = named && m.role != "user"
    Column(
        Modifier
            .fillMaxWidth()
            .padding(
                top = when {
                    startsAfterUser -> 10.dp
                    cardish -> 0.dp
                    else -> 4.dp
                },
                bottom = if (cardish) 0.dp else 4.dp,
            ),
        horizontalAlignment = if (mine) Alignment.End else Alignment.Start,
    ) {
        val clock = if (m.pending) "" else formatClock(m.createdAt)
        // A question wears the clock inside its own bubble, bottom right, the way
        // a chat app does. An answer carries it in its own footer line instead, so
        // the strip above is left for the badge and the tool name only.
        // The strip above an answer exists only to name who spoke and which tool
        // ran. The clock is in the footer next to the time used, so a main agent
        // answer draws no strip at all rather than an empty one.
        // A tool block names its own tool in its header, so repeating it on a
        // strip above the block printed the same word twice in a row.
        if (!mine && showBadge && !isTool) {
            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.Start,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                AgentBadge(m)
            }
        }
        if (toolish) {
            Column(
                Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                // The thinking that led to this call belongs to this request
                // alone. It rides on the call row, so it is shown above the
                // card rather than merged into the answer's one pill at the end
                // of the turn.
                if (m.reasoningContent.isNotBlank()) {
                    ThoughtPill(m.thinkingMs, m.reasoningContent)
                }
                // The card names the tool and what it was asked to do; the
                // call's own output folds away underneath. A tool block starts
                // collapsed: a long result is the one thing in a thread that is
                // noise until it is asked for, and the header already says
                // which tool ran.
                ToolCallCard(
                    name = toolCardName(m, block).ifBlank { if (m.role == "tool_result") "result" else "call" },
                    args = toolCardArgs(m, block),
                    body = body,
                    durationMs = toolCardDurationMs(m, block),
                    // A merged step is the result answering the call, so the
                    // step is over; a call with no result yet is the one still
                    // running.
                    done = toolCardDone(m),
                    failed = toolCardFailed(m, block),
                    onCopy = { onCopy(m) },
                    copyLabel = copyLabel,
                )
            }
        } else if (mine) {
            Surface(
                color = MaterialTheme.colorScheme.primaryContainer,
                contentColor = MaterialTheme.colorScheme.onPrimaryContainer,
                shape = UserBubbleShape,
                /* No elevation: the console separates two darks with a hairline. */
                tonalElevation = 0.dp,
                modifier = Modifier
                    .padding(top = 4.dp)
                    .widthIn(max = 760.dp)
                    // The bubble may only stretch to a maximum of eight-eights
                    // of the row on its own empty broad surface and then it wraps
                    // to the text width; this keeps empty space out of short text.
                    .wrapContentWidth(align = Alignment.End)
                    .clip(UserBubbleShape)
                    .combinedClickable(
                        // A tap that does nothing is worse than no tap: it
                        // announces itself as a button and then does not
                        // behave like one. Only the long press that copies is
                        // offered, and it says so.
                        onClick = {},
                        onLongClick = { onCopy(m) },
                        onLongClickLabel = copyLabel,
                    ),
            ) {
                val parts = splitAttachmentNote(body)
                Column(
                    Modifier.padding(start = 14.dp, end = 14.dp, top = 10.dp, bottom = 10.dp),
                    horizontalAlignment = Alignment.End,
                ) {
                    // Padding goes on the content, not on the Surface's own
                    // modifier chain: a Surface clips what it lays out to its
                    // shape, so padding the surface itself shaved the first
                    // character off the left of every line of every message.
                    if (parts.text.isNotBlank()) {
                        MarkdownText(
                            text = parts.text,
                            color = MaterialTheme.colorScheme.onPrimaryContainer,
                            fillWidth = false,
                        )
                    }
                    // The file names ride along as chips; the server path and
                    // the note aimed at the agent stay out of the bubble.
                    if (parts.attachments.isNotEmpty()) {
                        Row(
                            Modifier
                                .padding(top = 4.dp)
                                .horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            parts.attachments.forEach { AttachmentChip(it) }
                        }
                    }
                }
            }
            if (m.pending) {
                // Still on its way: a spinner and the word, no clock. The
                // clock arrives with the ack, and a time nobody sent yet would
                // read as a measurement rather than as waiting.
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    modifier = Modifier.padding(top = 2.dp, end = 2.dp),
                ) {
                    CircularProgressIndicator(
                        strokeWidth = 1.5.dp,
                        color = MaterialTheme.colorScheme.primary,
                        modifier = Modifier.size(10.dp),
                    )
                    Spacer(Modifier.size(5.dp))
                    Text(
                        stringResource(R.string.sending),
                        maxLines = 1,
                        softWrap = false,
                        style = clockStyle(),
                        color = clockTint(),
                    )
                }
            } else {
                Text(
                    text = clock,
                    maxLines = 1,
                    softWrap = false,
                    style = clockStyle(),
                    color = clockTint(),
                    modifier = Modifier.padding(top = 2.dp, end = 2.dp),
                )
            }
        } else if (block != null && block.type == Block.REASONING) {
            // A standalone thought with no words of its own: the pill is the
            // whole block.
            val thought = m.reasoningContent.ifBlank { block.text }
            if (thought.isNotBlank()) {
                ThoughtPill(if (block.thinkingMs > 0L) block.thinkingMs else m.thinkingMs, thought)
            }
        } else if (block != null && !block.known) {
            // A kind of content this app has never seen: the plain card, so
            // it stays readable with no app update.
            UnknownBlockCard(block)
        } else {
            // A finished request keeps its thinking only where the model
            // actually reasoned. A send-to-first-token figure with nothing
            // behind it is not a thought, so it earns no pill: "Thought for 2s"
            // over an answer the model never thought about is the same lie a
            // chevron onto an empty body would be.
            if (m.reasoningContent.isNotBlank()) {
                ThoughtPill(m.thinkingMs, m.reasoningContent)
            }
            // An answer is the page, not a bubble: the words sit straight on the
            // background and the turn is read from the gap above it. Only code
            // and quotes earn their own surface, which MarkdownText draws.
            Row(Modifier.fillMaxWidth()) {
                AgentRule(m)
                MarkdownText(
                    text = body,
                    color = MaterialTheme.colorScheme.onSurface,
                    fillWidth = false,
                    modifier = Modifier
                        .padding(top = if (startsAfterUser) 14.dp else 4.dp)
                        .padding(start = if (m.agent != "main" && m.agent.isNotBlank()) 10.dp else 0.dp)
                        .widthIn(max = 760.dp)
                        .weight(1f, fill = false)
                        .combinedClickable(
                        // A tap that does nothing is worse than no tap: it
                        // announces itself as a button and then does not
                        // behave like one. Only the long press that copies is
                        // offered, and it says so.
                        onClick = {},
                        onLongClick = { onCopy(m) },
                        onLongClickLabel = copyLabel,
                    ),
                )
            }
        }
        if (showFooter && !mine && !isTool) {
            MessageFooter(m, tokenFields)
        }
    }
}

/**
 * The footer of one answer: a single line naming the turn — the model, the speed
 * it wrote at, how long the turn took and when it landed.
 *
 * What the line contains, and in what order, lives in [TokenField], not here,
 * because providers differ in what they report and a reader may want a different
 * set. Drawing knows nothing about the format.
 */
@Composable
fun MessageFooter(
    m: ChatMessage,
    fields: List<TokenField> = TokenField.DEFAULT,
) {
    FooterLine(
        m.toTokenCounts(),
        fields,
    )
}

/**
 * One footer line. Each part gets its own mark in front of it so the eye can
 * find the figure it wants without reading the one before it, and the wall clock
 * goes to the far end, where it reads as the end of the turn rather than as
 * another figure in the middle of it.
 *
 * A part is drawn as pieces rather than as one string because the figures are
 * the reading and the words around them are the scale: bright and monospaced for
 * the number, dim for the unit, so a column of footers lines its figures up.
 */
@Composable
fun FooterLine(
    counts: TokenCounts,
    fields: List<TokenField> = TokenField.DEFAULT,
    modifier: Modifier = Modifier,
) {
    val entries = counts.entries(fields)
    val clock = counts.clockIfShown(fields)
    if (entries.isEmpty() && clock.isBlank()) return
    Row(
        modifier.fillMaxWidth().padding(top = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // The parts share what the clock leaves, and the clock is measured first
        // because a wall clock that runs into the elapsed time reads as one
        // number — "7.4s20:09" is a time nobody has ever seen. The model name is
        // the only part with no fixed length, so it is the one that gives way.
        Row(
            Modifier.weight(1f).clipToBounds(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            entries.forEachIndexed { index, entry ->
                // The gap is the whole separator now: a dot between two parts
                // read as a third figure in a line that is already dense, and
                // the mark in front of every part is separation enough.
                if (index > 0) Spacer(Modifier.width(10.dp))
                if (entry.field == TokenField.Model) {
                    // The model is named by a dot in the accent rather than by an
                    // icon: it is not a measurement, it is whose turn this was.
                    Box(
                        Modifier
                            .size(6.dp)
                            .clip(CircleShape)
                            .background(MaterialTheme.colorScheme.primary),
                    )
                    Spacer(Modifier.size(6.dp))
                } else {
                    Icon(footerIcon(entry.field), contentDescription = null, tint = MaterialTheme.colorScheme.primary, modifier = Modifier.size(12.dp))
                    Spacer(Modifier.size(4.dp))
                }
                entry.pieces.forEach { piece ->
                    Text(
                        piece.first,
                        style = MaterialTheme.typography.labelSmall,
                        // The harness draws this line at 26px on a 2.8125 px/dp
                        // screen, which is 9.2sp. Ten is what fits the whole
                        // model name on a 360dp thread without reaching for it.
                        fontSize = 12.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = if (piece.second) FontWeight.Normal else FontWeight.SemiBold,
                        color = if (piece.second) MaterialTheme.colorScheme.onSurfaceVariant
                        else MaterialTheme.colorScheme.onSurface,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = if (entry.field == TokenField.Model) {
                            Modifier.weight(1f, fill = false)
                        } else {
                            Modifier
                        },
                    )
                }
            }
        }
        if (clock.isNotBlank()) {
            Spacer(Modifier.width(12.dp))
            Text(
                clock,
                style = clockStyle(),
                color = clockTint(),
                maxLines = 1,
            )
        }
    }
}

/** The mark in front of a footer part: what kind of figure is about to follow. */
private fun footerIcon(field: TokenField): androidx.compose.ui.graphics.vector.ImageVector = when (field) {
    TokenField.Input -> Icons.Default.Download
    TokenField.Output -> Icons.Default.Upload
    TokenField.Rate -> Icons.Default.Bolt
    TokenField.Time -> Icons.Default.Schedule
    TokenField.Model -> Icons.Default.Schedule
}

/**
 * This message's counts, already split by the convention its provider used.
 * The cache numbers are the input side and the reasoning count is taken off the
 * answer, because those are the tokens that produced no words anyone read.
 */
fun ChatMessage.toTokenCounts(): TokenCounts = TokenCounts(
    cacheRead = cacheRead,
    // The footer's second input figure is fresh input, not just cache creation.
    // Use the provider's explicit convention, as the session strip does too.
    cacheWrite = freshInputTokens(),
    // Anthropic has no thinking count in its usage; OpenAI and Gemini report a
    // real one, zero on a model that does not think.
    reportsReasoning = inputIncludesCache,
    reasoning = reasoningTokens,
    output = (tokensOut - reasoningTokens).coerceAtLeast(0),
    // The rate is measured over the time the model spent writing and the
    // elapsed figure over the whole turn, because they answer different
    // questions: how fast does it type, and how long did I wait. Dividing by
    // the turn would fold the queue and every tool into "writing", which made a
    // fast answer read as 1t/s. Rows stored before the split carry no
    // generation time, so they fall back to the turn duration.
    ratePerSecond = if ((generationMs > 0 || durationMs > 0) && tokensOut > 0) {
        tokensOut * 1000.0 / (if (generationMs > 0) generationMs else durationMs).toDouble()
    } else 0.0,
    millis = durationMs,
    model = model,
    clock = if (createdAt > 0L) formatClock(createdAt) else "",
)

/**
 * The margin rule that says "this answer came from someone else". A two-pixel
 * line in the agent's own colour is enough to separate the voice from the main
 * thread, and it costs no reading at all.
 */
@Composable
fun AgentRule(m: ChatMessage) {
    if (m.role == "user" || m.agent == "main" || m.agent.isBlank()) return
    val color = when (m.agent) {
        "worker" -> MaterialTheme.colorScheme.secondary
        else -> return
    }
    Spacer(
        Modifier
            .width(2.dp)
            .fillMaxHeight()
            .clip(RoundedCornerShape(1.dp))
            .background(color),
    )
}

/**
 * Who is speaking, as a colour rather than a word.
 *
 * A label on every turn is something to read before the answer, and MAIN is
 * the one that needs no label at all because it is the conversation. A worker
 * answer is a thin coloured rule in the margin with its name in that same
 * colour above it: a reader knows it is a separate voice from the shape, not
 * from decoding a badge.
 */
@Composable
fun AgentBadge(m: ChatMessage) {
    val scheme = MaterialTheme.colorScheme
    val (labelRes, color) = when {
        m.role == "user" -> Pair(R.string.agent_user, scheme.primary)
        m.agent == "worker" -> Pair(R.string.agent_worker, scheme.secondary)
        else -> return
    }
    val label = stringResource(labelRes)
    Text(
        label,
        style = MaterialTheme.typography.labelSmall,
        fontWeight = FontWeight.Bold,
        color = color,
        modifier = Modifier.padding(end = 8.dp),
    )
}

/**
 * The answer while it is still streaming: the words so far and the block
 * cursor where the next one lands. The footer is added to the stored closing
 * answer after the tool loop exits, using the engine's aggregate statistics.
 */
@Composable
fun LiveAnswer(text: String) {
    val pulse by rememberInfiniteTransition(label = "live-cursor").animateFloat(
        initialValue = 1f,
        targetValue = 0f,
        animationSpec = infiniteRepeatable(
            animation = tween(500, easing = FastOutSlowInEasing),
            repeatMode = RepeatMode.Reverse,
        ),
        label = "live-cursor-alpha",
    )
    Column(Modifier.fillMaxWidth()) {
        Row(Modifier.fillMaxWidth()) {
            MarkdownText(
                text = text,
                modifier = Modifier.padding(top = 2.dp).weight(1f, fill = false),
                color = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.92f),
            )
            // The block the harness draws at the insertion point. It rides at
            // the row's end rather than mid-line: close enough to read as
            // "still writing" without re-laying every word around it.
            Box(
                Modifier
                    .padding(top = 6.dp, start = 4.dp)
                    .size(width = 7.dp, height = 15.dp)
                    .clip(RoundedCornerShape(1.dp))
                    .background(MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = pulse)),
            )
        }
    }
}

/**
 * What a finished turn kept of its thinking: send to first word, measured on
 * the phone, and what the model actually thought, as the daemon stored it.
 *
 * The pill opens when there is something behind it — the daemon's own
 * reasoning text — and stays closed otherwise: a chevron that opens onto
 * nothing would be the same lie the live pill refused.
 */
@Composable
private fun ThoughtPill(thinkingMs: Long, reasoning: String) {
    var open by remember { mutableStateOf(false) }
    val canOpen = reasoning.isNotBlank()
    val scheme = MaterialTheme.colorScheme
    // The same card a tool step wears: a small radius on both the card and its
    // recess, full width, so thinking reads as part of the turn's record rather
    // than as a stray rounded chip in the thread.
    val shape = MaterialTheme.shapes.small
    Surface(
        color = scheme.surfaceContainerHigh,
        shape = shape,
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .then(
                if (canOpen) {
                    Modifier.combinedClickable(
                        onClick = { open = !open },
                        onLongClick = null,
                        onLongClickLabel = null,
                    )
                } else {
                    Modifier
                },
            ),
    ) {
        Column(Modifier.padding(horizontal = 10.dp, vertical = 8.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Icon(
                    Icons.Default.AutoAwesome,
                    contentDescription = null,
                    tint = scheme.primary,
                    modifier = Modifier.size(14.dp),
                )
                Spacer(Modifier.size(8.dp))
                Text(
                    stringResource(R.string.thought),
                    style = MaterialTheme.typography.labelMedium,
                    color = scheme.onSurfaceVariant,
                    maxLines = 1,
                    modifier = Modifier.weight(1f),
                )
                if (thinkingMs > 0L) {
                    Spacer(Modifier.size(6.dp))
                    Text(
                        formatSeconds(thinkingMs),
                        style = MaterialTheme.typography.labelSmall,
                        fontFamily = FontFamily.Monospace,
                        color = scheme.onSurfaceVariant,
                        maxLines = 1,
                    )
                }
                if (canOpen) {
                    Spacer(Modifier.size(6.dp))
                    Icon(
                        if (open) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                        contentDescription = stringResource(
                            if (open) R.string.collapse else R.string.expand,
                        ),
                        tint = scheme.onSurfaceVariant,
                        modifier = Modifier.size(16.dp),
                    )
                }
            }
            AnimatedVisibility(
                visible = open && canOpen,
                enter = expandVertically(),
                exit = shrinkVertically(),
            ) {
                // The model's own words, in the same recess a tool's output
                // sits in: a different kind of text from the thread around it.
                // There is deliberately no scroll of its own and no cap on its
                // height: the thread is already the vertical scroller, and a
                // second one nested inside it on the same axis is the one thing
                // Compose refuses outright — it throws on the first frame the
                // opened thought is laid out, which is the crash this pill was
                // handing out. How tall the thinking is, is the thread's
                // business; the header closes it back up on a tap.
                Surface(
                    color = scheme.surfaceContainerLowest,
                    shape = RoundedCornerShape(4.dp),
                    modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
                ) {
                    Text(
                        reasoning,
                        style = MaterialTheme.typography.labelSmall,
                        fontFamily = FontFamily.Monospace,
                        color = scheme.onSurfaceVariant,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                    )
                }
            }
        }
    }
}

/**
 * The thinking of the turn in flight, as the harness draws it: a full-width
 * card with elapsed time and the reasoning text upstream actually exposed.
 * Every request shows the header; absent reasoning leaves the body empty.
 */
@Composable
fun ThinkingLive(
    elapsedMs: Long,
    reasoning: String,
    modifier: Modifier = Modifier,
) {
    val pulse by rememberInfiniteTransition(label = "thinking-live").animateFloat(
        initialValue = 0.45f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(900, easing = FastOutSlowInEasing),
            repeatMode = RepeatMode.Reverse,
        ),
        label = "thinking-live-alpha",
    )
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.small,
        modifier = modifier.fillMaxWidth(),
    ) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 10.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(
                    Icons.Default.AutoAwesome,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.primary.copy(alpha = pulse),
                    modifier = Modifier.size(14.dp),
                )
                Spacer(Modifier.size(8.dp))
                Text(
                    stringResource(R.string.thinking_title),
                    style = MaterialTheme.typography.labelMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = MaterialTheme.colorScheme.onSurface,
                )
                Spacer(Modifier.weight(1f))
                Text(
                    formatSeconds(elapsedMs),
                    style = MaterialTheme.typography.labelSmall,
                    fontFamily = FontFamily.Monospace,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                )
            }
            val lines = reasoning.lines().filter { it.isNotBlank() }.takeLast(4)
            if (lines.isNotEmpty()) {
                Spacer(Modifier.size(8.dp))
                // The row is only as tall as its lines, and the accent fills
                // that height: without the intrinsic the bar has nothing to
                // fill against and collapses to nothing.
                Row(Modifier.height(IntrinsicSize.Min)) {
                    Box(
                        Modifier
                            .width(1.5.dp)
                            .fillMaxHeight()
                            .clip(RoundedCornerShape(1.dp))
                            .background(MaterialTheme.colorScheme.primary.copy(alpha = 0.45f)),
                    )
                    Spacer(Modifier.size(10.dp))
                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        lines.forEach { line ->
                            Text(
                                line,
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.72f),
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }
    }
}

/**
 * The wait before a request has said anything: the phone has handed the turn to
 * the provider and is waiting for its first byte. The timer is time to first
 * token — the only figure there is until the model speaks — and it is a state of
 * its own, not a thought, so it wears no "Thought" and no reasoning body.
 */
@Composable
fun SendingLive(elapsedMs: Long, modifier: Modifier = Modifier) {
    val pulse by rememberInfiniteTransition(label = "sending-live").animateFloat(
        initialValue = 0.45f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(900, easing = FastOutSlowInEasing),
            repeatMode = RepeatMode.Reverse,
        ),
        label = "sending-live-alpha",
    )
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.small,
        modifier = modifier.fillMaxWidth(),
    ) {
        Row(
            Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                Icons.Default.Send,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.primary.copy(alpha = pulse),
                modifier = Modifier.size(14.dp),
            )
            Spacer(Modifier.size(8.dp))
            Text(
                stringResource(R.string.sending_request),
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.SemiBold,
                color = MaterialTheme.colorScheme.onSurface,
                maxLines = 1,
                modifier = Modifier.weight(1f),
            )
            Text(
                formatSeconds(elapsedMs),
                style = MaterialTheme.typography.labelSmall,
                fontFamily = FontFamily.Monospace,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
        }
    }
}

/**
 * Where one provider request is in the live thread: waiting for its first byte,
 * thinking with reasoning streaming, or done. Every request of a turn is one of
 * these, so a turn with three tool rounds wears three separate blocks in the
 * order they happened, rather than one block that keeps sinking to the bottom.
 */
enum class ThinkPhase { WAITING, THINKING, DONE }

/**
 * One request's thinking, as the harness draws it. The wait and the thought are
 * the same request seen at two moments, so they share a card: "Sending request
 * to provider…" until the first byte, then "Thinking…" with whatever reasoning
 * came, then — only if there was reasoning — the finished "Thought for …" pill.
 */
@Composable
fun LiveThink(
    phase: ThinkPhase,
    reasoning: String,
    elapsedMs: Long,
    modifier: Modifier = Modifier,
) {
    when (phase) {
        ThinkPhase.WAITING -> SendingLive(elapsedMs, modifier)
        ThinkPhase.THINKING -> ThinkingLive(elapsedMs, reasoning, modifier)
        // Done with nothing thought is not a thought: draw nothing rather than a
        // pill over an empty body.
        ThinkPhase.DONE -> if (reasoning.isNotBlank()) ThoughtPill(elapsedMs, reasoning)
    }
}

/**
 * The tool calls of the turn in flight, as one compact row each. A long
 * sentence per step ("— เสร็จแล้ว", "เครื่องมือ 3") is noise: the colour says
 * whether it is running, done or failed, and the name plus its arguments say
 * what it is doing.
 */
@Composable
fun ToolSteps(steps: List<ToolStep>) {
    Column(
        Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        steps.forEach { ToolStepCard(it) }
    }
}

/** One tool step of the live turn, on the same card a stored step gets. */
@Composable
fun ToolStepCard(step: ToolStep, nowMs: Long = 0L) {
    val running = !step.done
    ToolCallCard(
        name = step.name,
        args = step.args,
        body = step.result,
        durationMs = step.durationMs,
        done = step.done,
        failed = step.isError,
        running = running,
        runningMs = if (running && step.startedAtMs > 0L && nowMs > 0L) {
            (nowMs - step.startedAtMs).coerceAtLeast(0L)
        } else {
            0L
        },
    )
}

/**
 * The command a running step was given, with the block cursor where its output
 * will land. The `$` says whose line this is, the way a terminal does.
 */
@Composable
private fun CommandLine(command: String) {
    val pulse by rememberInfiniteTransition(label = "tool-cursor").animateFloat(
        initialValue = 1f,
        targetValue = 0f,
        animationSpec = infiniteRepeatable(
            animation = tween(500, easing = FastOutSlowInEasing),
            repeatMode = RepeatMode.Reverse,
        ),
        label = "tool-cursor-alpha",
    )
    Row(
        Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            "$",
            style = MaterialTheme.typography.labelSmall,
            fontFamily = FontFamily.Monospace,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.size(6.dp))
        Text(
            command,
            style = MaterialTheme.typography.labelSmall,
            fontFamily = FontFamily.Monospace,
            color = MaterialTheme.colorScheme.onSurface,
            maxLines = 3,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f, fill = false),
        )
        Spacer(Modifier.size(4.dp))
        Box(
            Modifier
                .size(width = 7.dp, height = 14.dp)
                .clip(RoundedCornerShape(1.dp))
                .background(MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = pulse)),
        )
    }
}

/**
 * A failed turn as a card with a retry button — the error is actionable, not
 * just a line of red text. Shown in the thread where the failure happened.
 */
@Composable
fun ErrorCard(
    message: String,
    onRetry: () -> Unit,
    onDismiss: () -> Unit,
) {
    Surface(
        color = MaterialTheme.colorScheme.errorContainer,
        contentColor = MaterialTheme.colorScheme.onErrorContainer,
        shape = MaterialTheme.shapes.medium,
        tonalElevation = 1.dp,
        modifier = Modifier
            .padding(top = 4.dp)
            .fillMaxWidth(),
    ) {
        Column(Modifier.padding(12.dp)) {
            Text(
                message,
                style = MaterialTheme.typography.bodySmall,
            )
            Row(
                Modifier
                    .fillMaxWidth()
                    .padding(top = 8.dp),
                horizontalArrangement = Arrangement.End,
            ) {
                TextButton(onClick = onDismiss) { Text(stringResource(R.string.dismiss)) }
                FilledTonalButton(onClick = onRetry) {
                    Icon(Icons.Default.Refresh, contentDescription = null, modifier = Modifier.size(16.dp))
                    Text("  " + stringResource(R.string.retry))
                }
            }
        }
    }
}


/**
 * One tool step of a turn, as a card: a badge, the tool's name, the one thing it
 * was asked to do, and how it ended.
 *
 * The header is not a sentence. The name is what a reader scans a thread for,
 * the arguments say which call this was — the same tool runs several times in a
 * turn — and the outcome is a single mark at the end of the row rather than a
 * word per step, because a word per step is a word to read on every step. The
 * output itself folds away underneath, where a long result is quiet until it is
 * asked for.
 */
@Composable
fun ToolCallCard(
    name: String,
    args: String,
    body: String,
    durationMs: Long,
    done: Boolean,
    failed: Boolean,
    /** Left null where there is nothing to copy yet, e.g. a step in flight. */
    onCopy: (() -> Unit)? = null,
    copyLabel: String = "",
    /**
     * A step still running draws itself open: the command it runs, a spinner
     * with its own elapsed time, and the block cursor where output lands. A
     * finished step keeps whatever the reader left it — open or folded.
     */
    running: Boolean = false,
    runningMs: Long = 0L,
) {
    var expanded by remember { mutableStateOf(false) }
    val expandLabel = stringResource(R.string.state_collapsed)
    val collapseLabel = stringResource(R.string.state_expanded)
    val open = expanded || running
    val scheme = MaterialTheme.colorScheme
    val shape = MaterialTheme.shapes.small
    // A step in flight is watched, not worked: tapping it folds nothing.
    val clickable = Modifier.then(
        if (running) Modifier
        else Modifier.combinedClickable(
            onClick = { expanded = !expanded },
            onLongClick = onCopy,
            // No long press, no label for one: a press that does nothing
            // announces itself as a button and then does not behave like one.
            onLongClickLabel = copyLabel.ifBlank { null },
        ),
    ).expandable(expanded, !running, expandLabel, collapseLabel)
    Surface(
        color = scheme.surfaceContainerHigh,
        shape = shape,
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .then(clickable),
    ) {
        Column(Modifier.padding(horizontal = 10.dp, vertical = 8.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                // The badge is what makes a tool step recognisable at arm's
                // length without reading it: the same small dark square on
                // every one of them.
                Box(
                    contentAlignment = Alignment.Center,
                    modifier = Modifier
                        .size(18.dp)
                        .clip(RoundedCornerShape(5.dp))
                        .background(scheme.surfaceContainerHighest),
                ) {
                    Text(
                        ">_",
                        fontFamily = FontFamily.Monospace,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Bold,
                        color = scheme.primary,
                    )
                }
                Spacer(Modifier.size(8.dp))
                Row(Modifier.weight(1f), verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        name,
                        style = MaterialTheme.typography.labelMedium,
                        fontWeight = FontWeight.Bold,
                        color = if (failed) scheme.error else scheme.onSurface,
                        maxLines = 1,
                    )
                    if (args.isNotBlank()) {
                        Spacer(Modifier.size(6.dp))
                        // The arguments are cut rather than wrapped: the header
                        // is a label, and all of it is in the body underneath.
                        Text(
                            args,
                            style = MaterialTheme.typography.labelSmall,
                            color = scheme.onSurfaceVariant,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                if (done) {
                    Spacer(Modifier.size(6.dp))
                    Icon(
                        if (failed) Icons.Default.Close else Icons.Default.Check,
                        contentDescription = stringResource(if (failed) R.string.tool_failed else R.string.tool_done),
                        tint = if (failed) scheme.error else scheme.primary,
                        modifier = Modifier.size(14.dp),
                    )
                }
                if (running) {
                    Spacer(Modifier.size(6.dp))
                    CircularProgressIndicator(
                        strokeWidth = 1.5.dp,
                        color = scheme.primary,
                        modifier = Modifier.size(12.dp),
                    )
                }
                // The clock runs while the step works, then freezes on the time
                // it took: a finished step keeps its figure so a turn's tools
                // can be compared by how long each one ran.
                if (durationMs > 0L || running) {
                    Spacer(Modifier.size(6.dp))
                    Text(
                        formatSeconds(if (running) runningMs else durationMs),
                        style = MaterialTheme.typography.labelSmall,
                        fontFamily = FontFamily.Monospace,
                        color = scheme.onSurfaceVariant,
                        maxLines = 1,
                    )
                }
                // A step in flight is already open, so it wears no chevron: the
                // mark would promise a fold that is not offered while it runs.
                if (!running) {
                    Spacer(Modifier.size(6.dp))
                    Icon(
                        if (open) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                        contentDescription = stringResource(if (open) R.string.collapse else R.string.expand),
                        tint = scheme.onSurfaceVariant,
                        modifier = Modifier.size(16.dp),
                    )
                }
            }
            AnimatedVisibility(
                visible = open,
                enter = expandVertically(),
                exit = shrinkVertically(),
            ) {
                // The output sits in its own recess, the way a code block does:
                // it is a different kind of text from the thread around it.
                Surface(
                    color = scheme.surfaceContainerLowest,
                    shape = RoundedCornerShape(4.dp),
                    modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
                ) {
                    if (running && body.isBlank()) {
                        // Nothing has come back yet: the command with the block
                        // cursor where its output will land.
                        CommandLine(args.ifBlank { name })
                    } else {
                        Text(
                            body.ifBlank { args },
                            style = MaterialTheme.typography.labelSmall,
                            fontFamily = FontFamily.Monospace,
                            color = scheme.onSurfaceVariant,
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp),
                        )
                    }
                }
            }
        }
    }
}


/** One attached file inside a user bubble: the name and its kind, nothing else. */
@Composable
private fun AttachmentChip(file: AttachmentRef) {
    val kind = when {
        file.mime.startsWith("image/") -> "Image"
        file.mime.startsWith("video/") -> "Video"
        file.mime.startsWith("audio/") -> "Audio"
        file.mime.startsWith("text/") -> "Text"
        file.mime.isBlank() -> ""
        else -> file.mime.substringBefore('/')
    }
    Surface(
        color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.16f),
        shape = MaterialTheme.shapes.small,
    ) {
        Row(
            Modifier.padding(start = 8.dp, end = 10.dp, top = 5.dp, bottom = 5.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                Icons.Default.InsertDriveFile,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.onPrimaryContainer,
                modifier = Modifier.size(14.dp),
            )
            Spacer(Modifier.size(6.dp))
            Text(
                if (kind.isBlank()) file.name else "${file.name} · $kind",
                style = MaterialTheme.typography.labelSmall,
                fontFamily = FontFamily.Monospace,
                color = MaterialTheme.colorScheme.onPrimaryContainer,
                maxLines = 1,
            )
        }
    }
}

/**
 * The semantics a row that opens and closes owes a screen reader: it is a
 * button, and it says whether it is open. Without this the row announced itself
 * as plain text that happened to move things when tapped.
 */
private fun Modifier.expandable(
    expanded: Boolean,
    enabled: Boolean,
    expandLabel: String,
    collapseLabel: String,
): Modifier = if (!enabled) this else this.semantics {
    role = Role.Button
    stateDescription = if (expanded) collapseLabel else expandLabel
}

/**
 * How tall the goals card's expanded body is allowed to get. About a dozen
 * short rows: enough to read the open work at a glance, small enough that the
 * bar it lives in never takes more than a fifth of the screen from the thread.
 */
private val GoalsBodyMax = 168.dp

/**
 * The chat's goals and plans, mirrored from the engine after every turn and
 * every goal or plan tool. Collapsed it is one line — title and open count;
 * expanded it is three sections that separate what is in progress from what
 * succeeded and what was dropped.
 *
 * It is drawn in the bar above the composer, next to the session's counts: the
 * goals are part of what the run is doing, and at the top of the thread they sat
 * where nobody had to be looking. The body is capped and scrolls inside the
 * card because a bottom bar takes its height off the conversation, and a long
 * list of finished goals would push the thread up out of the screen.
 */
@Composable
fun GoalsCard(page: com.tulipskun.aixodia.data.remote.ObjectivesPage) {
    var expanded by remember { mutableStateOf(false) }
    val open = (page.goals + page.plans).count { it.status == "open" }
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.small,
        modifier = Modifier
            .padding(top = 4.dp)
            .fillMaxWidth(),
    ) {
        Column(Modifier.padding(horizontal = 10.dp, vertical = 4.dp)) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .clickable { expanded = !expanded }
                    .expandable(
                        expanded,
                        true,
                        stringResource(R.string.state_collapsed),
                        stringResource(R.string.state_expanded),
                    )
                    .padding(vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                    contentDescription = null,
                    modifier = Modifier.size(18.dp),
                    tint = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Spacer(Modifier.size(6.dp))
                Text(
                    stringResource(R.string.goals_title),
                    style = MaterialTheme.typography.labelLarge,
                    color = MaterialTheme.colorScheme.onSurface,
                )
                Spacer(Modifier.size(8.dp))
                Text(
                    stringResource(R.string.goals_open_count, open),
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            AnimatedVisibility(
                visible = expanded,
                enter = expandVertically(),
                exit = shrinkVertically(),
            ) {
                Column(
                    Modifier
                        .padding(bottom = 6.dp)
                        .heightIn(max = GoalsBodyMax)
                        .verticalScroll(rememberScrollState()),
                ) {
                    GoalsSection(
                        stringResource(R.string.goals_in_progress),
                        page.goals.map { it to "goal" } + page.plans.map { it to "plan" },
                        "open",
                    )
                    GoalsSection(
                        stringResource(R.string.goals_completed),
                        page.goals.map { it to "goal" } + page.plans.map { it to "plan" },
                        "done",
                    )
                    GoalsSection(
                        stringResource(R.string.goals_dropped),
                        page.goals.map { it to "goal" } + page.plans.map { it to "plan" },
                        "dropped",
                    )
                }
            }
        }
    }
}

@Composable
private fun GoalsSection(
    title: String,
    rows: List<Pair<com.tulipskun.aixodia.data.remote.ObjectiveRow, String>>,
    status: String,
) {
    val inSection = rows.filter { it.first.status == status }
    Text(
        title,
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(top = 6.dp),
    )
    if (inSection.isEmpty()) {
        Text(
            stringResource(R.string.goals_none),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.7f),
        )
        return
    }
    inSection.forEach { (row, kind) ->
        Row(
            Modifier.padding(start = 4.dp, top = 1.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                when (status) {
                    "done" -> "✓"
                    "dropped" -> "✕"
                    else -> "○"
                },
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.size(6.dp))
            Text(
                row.content,
                style = MaterialTheme.typography.bodySmall.copy(
                    textDecoration = if (status == "dropped")
                        androidx.compose.ui.text.style.TextDecoration.LineThrough else null,
                ),
                color = MaterialTheme.colorScheme.onSurface,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            Spacer(Modifier.size(6.dp))
            Text(
                kind,
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

/** The markers the engine wraps its reminder in. */
internal const val REMINDER_OPEN = "<system-remind>"
internal const val REMINDER_CLOSE = "</system-remind>"

/** One line of the reminder: the id the model uses, its status, and its text. */
internal data class ReminderItem(val id: String, val status: String, val text: String)

/**
 * The reminder split into what it says and the two lists it carries.
 *
 * [intro] is the sentence the engine writes for the model — kept, because the
 * reader is looking at the request the model was given, but drawn as the note
 * it is rather than as something the assistant said.
 */
internal data class ReminderNote(
    val intro: String,
    val goals: List<ReminderItem>,
    val plans: List<ReminderItem>,
)

private val REMINDER_ITEM = Regex("""^-\s+\[([^\]]+)]\s+(\S+)\s*·\s*(.*)$""")

/**
 * Reads the `<system-remind>` block the engine puts at the head of a request.
 *
 * Returns null when the text carries no list — an empty reminder, or a daemon
 * that formats it differently — so the caller can fall back to the plain text
 * instead of drawing an empty card.
 */
internal fun parseReminder(text: String): ReminderNote? {
    val body = noteText(text)
    if (body.isEmpty()) return null
    var section = ""
    var sawList = false
    val goals = mutableListOf<ReminderItem>()
    val plans = mutableListOf<ReminderItem>()
    val intro = StringBuilder()
    body.lineSequence().forEach { raw ->
        val line = raw.trim()
        when {
            line.equals("Goals:", ignoreCase = true) -> {
                section = "goals"
                sawList = true
            }
            line.equals("Plans:", ignoreCase = true) -> {
                section = "plans"
                sawList = true
            }
            line.isEmpty() -> Unit
            else -> {
                val found = REMINDER_ITEM.matchEntire(line)
                if (found != null && section.isNotEmpty()) {
                    val (id, status, content) = found.destructured
                    val item = ReminderItem(id, status, content.trim())
                    if (section == "plans") plans += item else goals += item
                } else if (!sawList) {
                    if (intro.isNotEmpty()) intro.append(' ')
                    intro.append(line)
                }
            }
        }
    }
    if (goals.isEmpty() && plans.isEmpty()) return null
    return ReminderNote(intro.toString(), goals, plans)
}

/** The reminder's text with its markers taken off. */
internal fun noteText(text: String): String =
    text.replace(REMINDER_OPEN, "").replace(REMINDER_CLOSE, "").trim()

/**
 * The goals and plans the request carries, drawn as a system note.
 *
 * The engine places this list at the head of every request for the whole chat
 * rather than re-writing it round by round, so an item keeps its place after it
 * is done or dropped and the reader sees the same list the model does. It is
 * the engine talking, not the assistant, so it says so: the block is labelled
 * `system`, sits in a surface of its own, and its list carries the same status
 * marks the goals card uses. The sentence written for the model stays, dimmed,
 * because the block is the request as it was sent.
 */
@Composable
fun SystemReminder(text: String) {
    val note = remember(text) { parseReminder(text) }
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLow,
        shape = MaterialTheme.shapes.small,
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 4.dp),
    ) {
        Column(Modifier.padding(horizontal = 10.dp, vertical = 8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Surface(
                    color = MaterialTheme.colorScheme.secondaryContainer,
                    shape = RoundedCornerShape(4.dp),
                ) {
                    Text(
                        stringResource(R.string.reminder_role),
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSecondaryContainer,
                        modifier = Modifier.padding(horizontal = 5.dp, vertical = 1.dp),
                    )
                }
                Spacer(Modifier.size(6.dp))
                Text(
                    stringResource(R.string.reminder_title),
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            if (note == null) {
                MarkdownText(
                    text = noteText(text),
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(top = 6.dp),
                )
                return@Column
            }
            if (note.intro.isNotEmpty()) {
                Text(
                    note.intro,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.8f),
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(top = 4.dp),
                )
            }
            ReminderSection(stringResource(R.string.reminder_goals), note.goals)
            ReminderSection(stringResource(R.string.reminder_plans), note.plans)
        }
    }
}

@Composable
private fun ReminderSection(title: String, items: List<ReminderItem>) {
    if (items.isEmpty()) return
    Text(
        title,
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(top = 6.dp),
    )
    items.forEach { item ->
        Row(
            Modifier.padding(start = 4.dp, top = 1.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                when (item.status) {
                    "done" -> "✓"
                    "dropped" -> "✕"
                    else -> "○"
                },
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.size(6.dp))
            Text(
                item.text,
                style = MaterialTheme.typography.bodySmall.copy(
                    textDecoration = if (item.status == "dropped")
                        androidx.compose.ui.text.style.TextDecoration.LineThrough else null,
                ),
                color = MaterialTheme.colorScheme.onSurface,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

/**
 * The engine trimmed the prompt to make this request fit: whole older turns
 * fell out of the context window. The marker says how many were kept and lets
 * the reader see what the dropped turns were about.
 */
@Composable
fun CompactMarker(keptTurns: Int, droppedTurns: Int, summary: List<String>) {
    var expanded by remember { mutableStateOf(false) }
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerLowest,
        shape = MaterialTheme.shapes.small,
        modifier = Modifier
            .padding(top = 4.dp)
            .fillMaxWidth(),
    ) {
        Column(Modifier.padding(horizontal = 10.dp, vertical = 4.dp)) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .clickable(summary.isNotEmpty()) { expanded = !expanded }
                    .expandable(
                        expanded,
                        summary.isNotEmpty(),
                        stringResource(R.string.state_collapsed),
                        stringResource(R.string.state_expanded),
                    )
                    .padding(vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (summary.isNotEmpty()) {
                    Icon(
                        if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp),
                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Spacer(Modifier.size(6.dp))
                }
                Text(
                    stringResource(R.string.compact_marker, keptTurns, droppedTurns),
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            AnimatedVisibility(
                visible = expanded && summary.isNotEmpty(),
                enter = expandVertically(),
                exit = shrinkVertically(),
            ) {
                Column(Modifier.padding(bottom = 4.dp)) {
                    summary.forEach { line ->
                        Text(
                            "· $line",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}
