package com.semanticcraft.koe.ui.leaves

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Subtitles
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.semanticcraft.koe.core.HostSessionStore
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTheme

@Composable
fun AndroidLiveCaptionBar(
    store: HostSessionStore,
    onOpenRecord: (String) -> Unit,
    modifier: Modifier = Modifier,
    compact: Boolean = false,
) {
    val captionState by store.liveCaption.collectAsStateWithLifecycle()
    val caption = captionState ?: return
    val colors = KoeTheme.colors

    Surface(
        modifier = modifier
            .fillMaxWidth()
            .testTag("live-caption-bar"),
        shape = KoeShapes.control,
        color = colors.bgSubtle,
        border = BorderStroke(0.5.dp, colors.border),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(start = 12.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                imageVector = Icons.Outlined.Subtitles,
                contentDescription = null,
                tint = colors.brand,
                modifier = Modifier.size(16.dp),
            )

            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(1.dp),
            ) {
                Text(
                    text = caption.status,
                    color = colors.textMuted,
                    fontSize = KoeFontSizes.xs,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = caption.text.ifBlank { "开始说话，字幕会显示在这里" },
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.xs,
                    maxLines = if (compact) 1 else 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.testTag("live-caption-text"),
                )
            }

            TextButton(
                onClick = { onOpenRecord(caption.recordId) },
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
            ) {
                Text(
                    text = "查看",
                    color = colors.accent,
                    fontSize = KoeFontSizes.xs,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }
}
