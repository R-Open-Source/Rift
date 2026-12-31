package org.ropensource.rift

import androidx.compose.runtime.Composable

// No account SDK, prompts or associated UI in this build.
@Composable
internal fun AccountAction(@Suppress("UNUSED_PARAMETER") model: SessionModel) = Unit

@Composable
internal fun ForegroundSync(@Suppress("UNUSED_PARAMETER") model: SessionModel) = Unit
