package io.lanremoteapp.android

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.provider.Settings
import android.widget.Toast
import androidx.core.content.FileProvider
import androidx.core.net.toUri
import java.io.File
import java.io.IOException
import java.net.SocketTimeoutException
import java.nio.file.FileSystemException
import javax.net.ssl.SSLException

@Suppress("DEPRECATION") // The integer flags overload also works on API 26–32.
internal fun Context.installedVersion(): String {
    val version = try {
        packageManager.getPackageInfo(packageName, 0).versionName
    } catch (_: PackageManager.NameNotFoundException) {
        null
    }
    return version?.takeIf { it.isNotBlank() } ?: "0.3.0"
}

// Called only on an explicit install tap, immediately after the fresh on-disk check.
// Returning from Settings leaves the verified package ready for another explicit tap.
internal fun Context.openUpdateInstaller(apk: File): String? {
    if (!packageManager.canRequestPackageInstalls()) {
        val guidance = "请允许窗渡 PaneFerry 安装未知应用，返回后再点「安装更新」。"
        Toast.makeText(this, guidance, Toast.LENGTH_LONG).show()
        startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, "package:$packageName".toUri())
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        return guidance
    }
    val uri = FileProvider.getUriForFile(this, "$packageName.update_provider", apk)
    startActivity(Intent(Intent.ACTION_VIEW)
        .setDataAndType(uri, "application/vnd.android.package-archive")
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK))
    return null
}

internal fun Context.openUpdatePage(url: String) {
    if (!validateUpdateUrl(url)) return
    try {
        startActivity(Intent(Intent.ACTION_VIEW, url.toUri()).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    } catch (_: ActivityNotFoundException) {
        Toast.makeText(this, "找不到可打开发布页的浏览器。", Toast.LENGTH_LONG).show()
    } catch (_: SecurityException) {
        Toast.makeText(this, "系统不允许打开浏览器。", Toast.LENGTH_LONG).show()
    }
}

internal fun updateError(error: Exception) = when (error) {
    is UpdateException -> error.message ?: "更新失败，请重试。"
    is SocketTimeoutException -> "连接 GitHub 超时，请检查网络后重试。"
    is SSLException -> "无法验证 GitHub 的安全连接，请检查系统时间和网络。"
    is FileSystemException -> "无法读写安装包，请检查存储空间后重试。"
    is IOException -> "无法获取更新，请检查网络连接和存储空间后重试。"
    is ActivityNotFoundException -> "无法打开系统安装器或设置，请从发布页手动安装。"
    is SecurityException -> "系统不允许安装，请检查「安装未知应用」权限。"
    else -> "更新失败，请重试或查看发布页。"
}
