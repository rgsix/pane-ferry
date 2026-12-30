package io.lanremoteapp.android

import android.text.format.Formatter
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

internal sealed interface UpdateState {
    val info: UpdateCheckResult? get() = null
    data object Idle : UpdateState
    data object Checking : UpdateState
    class Checked(override val info: UpdateCheckResult) : UpdateState
    class Downloading(override val info: UpdateCheckResult, val bytes: Long) : UpdateState
    class Verifying(override val info: UpdateCheckResult) : UpdateState
    class Ready(override val info: UpdateCheckResult, val guidance: String? = null) : UpdateState
    class Failed(override val info: UpdateCheckResult?, val message: String) : UpdateState
}

@Composable
internal fun VersionAndUpdates(model: HomeModel) {
    val state = model.updateState
    val info = state.info
    val current = "v${model.versionName}"
    val version = if (info?.updateAvailable == true) "$current → v${info.latestVersion}" else current
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text("版本与更新", style = MaterialTheme.typography.titleMedium)
                if (state is UpdateState.Checked && !state.info.updateAvailable) Muted("当前已是最新版本 $current")
                else Muted(version)
            }
            when {
                state is UpdateState.Idle -> FilledTonalButton(model::checkForUpdates) {
                    ActionLabel(UiIcons.Refresh, "检查更新")
                }
                state is UpdateState.Downloading -> TextButton(model::cancelUpdateDownload) { Text("取消下载") }
                info != null && state !is UpdateState.Verifying -> TextButton(model::checkForUpdates) {
                    ActionLabel(UiIcons.Refresh, "重新检查")
                }
            }
        }
        when (state) {
            UpdateState.Idle -> Muted("仅在手动检查或下载时连接 GitHub。")
            UpdateState.Checking -> UpdateBusy("正在检查更新…")
            is UpdateState.Checked -> {
                if (state.info.updateAvailable) ReleaseDetails(state.info)
                UpdateActions(model, state)
            }
            is UpdateState.Downloading -> {
                val context = LocalContext.current
                val total = checkNotNull(state.info.asset).size
                LinearProgressIndicator(progress = { state.bytes.toFloat() / total }, modifier = Modifier.fillMaxWidth())
                Muted("${Formatter.formatShortFileSize(context, state.bytes)} / ${Formatter.formatShortFileSize(context, total)}" +
                    "  ·  ${state.bytes * 100 / total}%")
            }
            is UpdateState.Verifying -> UpdateBusy("正在校验 SHA-256…")
            is UpdateState.Ready -> {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Icon(UiIcons.Check, null, Modifier.size(18.dp), tint = MaterialTheme.colorScheme.online)
                    Text("SHA-256 校验通过", style = MaterialTheme.typography.titleSmall)
                }
                Muted("若调试版与发布版签名不同，Android 可能拒绝覆盖安装。卸载后需重新配对。")
                state.guidance?.let { Warning(it) }
                UpdateActions(model, state)
            }
            is UpdateState.Failed -> {
                Warning(state.message)
                UpdateActions(model, state)
            }
        }
    }
}

@Composable
private fun UpdateBusy(label: String) {
    LinearProgressIndicator(Modifier.fillMaxWidth())
    Muted(label)
}

@Composable
private fun ReleaseDetails(info: UpdateCheckResult) {
    if (info.releaseNotes.isNotBlank()) {
        Text(info.releaseNotes.trim().take(2048), style = MaterialTheme.typography.bodyMedium,
            maxLines = 5, overflow = TextOverflow.Ellipsis)
    }
    val apk = info.asset
    if (apk == null) {
        Warning("此版本没有适用于本机的 APK（arm64-v8a，最大 256 MiB），请查看发布页。")
        return
    }
    val size = Formatter.formatShortFileSize(LocalContext.current, apk.size)
    Muted("${apk.name}  ·  $size")
    val hash = info.expectedSha256
    if (hash == null) Warning("发布页未提供此 APK 的有效 SHA-256，无法在应用内下载。")
    else Muted("SHA-256  ${hash.take(12)}…${hash.takeLast(8)}")
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun UpdateActions(model: HomeModel, state: UpdateState) {
    FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        when (state) {
            is UpdateState.Checked -> if (state.info.canDownload) {
                Button(model::downloadUpdate) { Text("下载并校验 APK") }
            }
            is UpdateState.Ready -> Button(model::installUpdate) { Text("安装更新") }
            is UpdateState.Failed -> FilledTonalButton(
                if (state.info?.canDownload == true) model::downloadUpdate else model::checkForUpdates,
            ) { Text("重试") }
            else -> Unit
        }
        TextButton(model::openReleasePage, Modifier.semantics { contentDescription = "在浏览器打开发布页" }) {
            val current = state is UpdateState.Checked && !state.info.updateAvailable
            ActionLabel(UiIcons.OpenInNew, if (current) "发布页" else "打开发布页")
        }
    }
}
