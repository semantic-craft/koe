package com.semanticcraft.koe.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.OpenInNew
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.semanticcraft.koe.core.SourceSnapshot
import com.semanticcraft.koe.core.TimeLabel
import com.semanticcraft.koe.ui.components.KoeBadge
import com.semanticcraft.koe.ui.components.KoeModalSheet
import com.semanticcraft.koe.ui.components.KoePrimaryButton
import com.semanticcraft.koe.ui.theme.KoeFontSizes
import com.semanticcraft.koe.ui.theme.KoeShapes
import com.semanticcraft.koe.ui.theme.KoeTheme

@Composable
internal fun SourceEvidenceSheet(
    source: SourceSnapshot,
    onDismiss: () -> Unit,
    onJumpToRecord: () -> Unit,
) {
    val colors = KoeTheme.colors
    KoeModalSheet(onDismissRequest = onDismiss) {
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "原文来源",
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.md,
                    fontWeight = FontWeight.SemiBold,
                )
                Spacer(modifier = Modifier.weight(1f))
                KoePrimaryButton(
                    title = "关闭",
                    isPrimary = false,
                    onClick = onDismiss,
                    modifier = Modifier.testTag("source-evidence-close"),
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text(
                    text = source.title,
                    color = colors.textPrimary,
                    fontSize = KoeFontSizes.sm,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.weight(1f),
                )
                KoeBadge(text = TimeLabel.duration(source.startMs), tint = colors.textSecondary)
            }

            Surface(
                shape = KoeShapes.control,
                color = colors.bgSubtle,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text(
                    text = source.quote,
                    color = colors.textSecondary,
                    fontSize = KoeFontSizes.sm,
                    modifier = Modifier.padding(12.dp),
                )
            }

            KoePrimaryButton(
                title = "打开完整记录",
                icon = Icons.AutoMirrored.Outlined.OpenInNew,
                isPrimary = true,
                onClick = onJumpToRecord,
            )
        }
    }
}
