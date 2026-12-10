package com.semanticcraft.koe.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

object KoeFontSizes {
    val xs = 12.sp
    val sm = 14.sp
    val md = 16.sp
    val lg = 22.sp
}

const val KoeTabularDigits = "tnum"

object KoeShapes {
    val control = RoundedCornerShape(10.dp)
    val card = RoundedCornerShape(16.dp)
    val largeCard = RoundedCornerShape(20.dp)
    val sheetTop = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp)
    val pill = RoundedCornerShape(percent = 50)
}

@Immutable
data class KoePalette(
    val surface0: Color,
    val surface1: Color,
    val bgPanel: Color,
    val bgSubtle: Color,
    val surfaceContainerHigh: Color,
    val sheetSurface: Color,
    val border: Color,
    val accent: Color,
    val onAccent: Color,
    val accentSoft: Color,
    val brand: Color,
    val brandLive: Color,
    val brandSoft: Color,
    val textPrimary: Color,
    val textSecondary: Color,
    val textMuted: Color,
    val success: Color,
    val warning: Color,
    val danger: Color,
)

private val LightKoePalette = KoePalette(
    surface0 = Color(0xFFFFFFFF),
    surface1 = Color(0xFFFFFFFF),
    bgPanel = Color(0xFFF4F5F7),
    bgSubtle = Color(0xFFECEEF1),
    surfaceContainerHigh = Color(0xFFE4E6EB),
    sheetSurface = Color(0xFFFFFFFF),
    border = Color(0xFFE2E4E9),
    accent = Color(0xFF1A1B1F),
    onAccent = Color(0xFFFFFFFF),
    accentSoft = Color(0xFFEAECEF),
    brand = Color(0xFFC83718),
    brandLive = Color(0xFFFF5A36),
    brandSoft = Color(0xFFFDEEEB),
    textPrimary = Color(0xFF1A1B1F),
    textSecondary = Color(0xFF52555E),
    textMuted = Color(0xFF646873),
    success = Color(0xFF237043),
    warning = Color(0xFF8C580A),
    danger = Color(0xFFC0343B),
)

private val DarkKoePalette = KoePalette(
    surface0 = Color(0xFF131417),
    surface1 = Color(0xFF1A1B1F),
    bgPanel = Color(0xFF111215),
    bgSubtle = Color(0xFF22242A),
    surfaceContainerHigh = Color(0xFF2B2D35),
    sheetSurface = Color(0xFF1E2026),
    border = Color(0xFF2E3038),
    accent = Color(0xFFF3F4F6),
    onAccent = Color(0xFF111215),
    accentSoft = Color(0xFF282A32),
    brand = Color(0xFFFF6B4A),
    brandLive = Color(0xFFFF5A36),
    brandSoft = Color(0xFF331D19),
    textPrimary = Color(0xFFF3F4F6),
    textSecondary = Color(0xFFB5B8C2),
    textMuted = Color(0xFF9397A4),
    success = Color(0xFF4ADE80),
    warning = Color(0xFFFBBF24),
    danger = Color(0xFFF87171),
)

private val KoeLightColorScheme = lightColorScheme(
    primary = LightKoePalette.accent,
    onPrimary = LightKoePalette.onAccent,
    primaryContainer = LightKoePalette.accentSoft,
    onPrimaryContainer = LightKoePalette.textPrimary,
    secondary = LightKoePalette.textSecondary,
    onSecondary = LightKoePalette.surface0,
    secondaryContainer = LightKoePalette.accentSoft,
    onSecondaryContainer = LightKoePalette.textPrimary,
    tertiary = LightKoePalette.brand,
    onTertiary = Color.White,
    tertiaryContainer = LightKoePalette.brandSoft,
    onTertiaryContainer = LightKoePalette.brand,
    background = LightKoePalette.bgPanel,
    onBackground = LightKoePalette.textPrimary,
    surface = LightKoePalette.bgPanel,
    onSurface = LightKoePalette.textPrimary,
    surfaceVariant = LightKoePalette.bgSubtle,
    onSurfaceVariant = LightKoePalette.textSecondary,
    surfaceContainerLowest = LightKoePalette.surface1,
    surfaceContainerLow = LightKoePalette.surface1,
    surfaceContainer = LightKoePalette.bgSubtle,
    surfaceContainerHigh = LightKoePalette.surfaceContainerHigh,
    surfaceContainerHighest = LightKoePalette.border,
    outline = LightKoePalette.border,
    outlineVariant = LightKoePalette.border,
    error = LightKoePalette.danger,
    onError = Color.White,
)

private val KoeDarkColorScheme = darkColorScheme(
    primary = DarkKoePalette.accent,
    onPrimary = DarkKoePalette.onAccent,
    primaryContainer = DarkKoePalette.accentSoft,
    onPrimaryContainer = DarkKoePalette.textPrimary,
    secondary = DarkKoePalette.textSecondary,
    onSecondary = DarkKoePalette.surface0,
    secondaryContainer = DarkKoePalette.accentSoft,
    onSecondaryContainer = DarkKoePalette.textPrimary,
    tertiary = DarkKoePalette.brand,
    onTertiary = DarkKoePalette.onAccent,
    tertiaryContainer = DarkKoePalette.brandSoft,
    onTertiaryContainer = DarkKoePalette.brand,
    background = DarkKoePalette.bgPanel,
    onBackground = DarkKoePalette.textPrimary,
    surface = DarkKoePalette.bgPanel,
    onSurface = DarkKoePalette.textPrimary,
    surfaceVariant = DarkKoePalette.bgSubtle,
    onSurfaceVariant = DarkKoePalette.textSecondary,
    surfaceContainerLowest = DarkKoePalette.bgPanel,
    surfaceContainerLow = DarkKoePalette.surface1,
    surfaceContainer = DarkKoePalette.bgSubtle,
    surfaceContainerHigh = DarkKoePalette.surfaceContainerHigh,
    surfaceContainerHighest = DarkKoePalette.border,
    outline = DarkKoePalette.border,
    outlineVariant = DarkKoePalette.border,
    error = DarkKoePalette.danger,
    onError = DarkKoePalette.surface0,
)

private val KoeTypography = Typography(
    headlineSmall = TextStyle(fontSize = KoeFontSizes.lg, fontWeight = FontWeight.SemiBold, lineHeight = 28.sp),
    titleLarge = TextStyle(fontSize = KoeFontSizes.lg, fontWeight = FontWeight.SemiBold, lineHeight = 28.sp),
    titleMedium = TextStyle(fontSize = KoeFontSizes.md, fontWeight = FontWeight.SemiBold, lineHeight = 22.sp),
    titleSmall = TextStyle(fontSize = KoeFontSizes.sm, fontWeight = FontWeight.SemiBold, lineHeight = 20.sp),
    bodyLarge = TextStyle(fontSize = KoeFontSizes.md, fontWeight = FontWeight.Normal, lineHeight = 22.sp),
    bodyMedium = TextStyle(fontSize = KoeFontSizes.sm, fontWeight = FontWeight.Normal, lineHeight = 20.sp),
    bodySmall = TextStyle(fontSize = KoeFontSizes.xs, fontWeight = FontWeight.Normal, lineHeight = 16.sp),
    labelLarge = TextStyle(fontSize = KoeFontSizes.sm, fontWeight = FontWeight.Medium, lineHeight = 18.sp),
    labelMedium = TextStyle(fontSize = KoeFontSizes.xs, fontWeight = FontWeight.Medium, lineHeight = 16.sp),
    labelSmall = TextStyle(fontSize = KoeFontSizes.xs, fontWeight = FontWeight.Medium, lineHeight = 16.sp),
)

private val KoeMaterialShapes = Shapes(
    small = KoeShapes.control,
    medium = KoeShapes.card,
    large = KoeShapes.largeCard,
)

@Suppress("ComposeCompositionLocalUsage")
private val LocalKoeColors = staticCompositionLocalOf { LightKoePalette }

object KoeTheme {
    val colors: KoePalette
        @Composable
        @ReadOnlyComposable
        get() = LocalKoeColors.current
}

@Composable
fun KoeTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    val palette = if (darkTheme) DarkKoePalette else LightKoePalette
    val colorScheme = if (darkTheme) KoeDarkColorScheme else KoeLightColorScheme

    CompositionLocalProvider(LocalKoeColors provides palette) {
        MaterialTheme(
            colorScheme = colorScheme,
            typography = KoeTypography,
            shapes = KoeMaterialShapes,
            content = content,
        )
    }
}
