package io.lanremoteapp.android

import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONException
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URI
import java.net.URISyntaxException
import java.net.URL
import java.nio.file.Files
import java.nio.file.LinkOption.NOFOLLOW_LINKS
import java.nio.file.StandardCopyOption.ATOMIC_MOVE
import java.nio.file.StandardOpenOption.CREATE_NEW
import java.nio.file.attribute.BasicFileAttributes
import java.security.MessageDigest
import kotlin.coroutines.coroutineContext

private const val API = "https://api.github.com/repos/rgsix/pane-ferry/releases/latest"
private const val RELEASES = "https://github.com/rgsix/pane-ferry/releases"
internal const val LATEST_RELEASE_PAGE = "$RELEASES/latest"
private const val MAX_APK = 256L * 1024 * 1024
private const val MISMATCH = "SHA-256 校验失败，安装包可能已损坏，请重新下载。"
private const val INVALID_URL = "更新地址不属于受信任的 GitHub 主机。"
private const val INVALID_RELEASE = "无法解析 GitHub 发布信息。"

internal class UpdateException(message: String) : IOException(message)

internal class AppSemVer private constructor(
    private val core: List<ULong>,
    private val pre: List<String>,
) : Comparable<AppSemVer> {
    val stable get() = pre.isEmpty()

    companion object {
        private val identifier = Regex("[A-Za-z0-9-]+")
        private fun number(value: String): ULong? {
            if (value.length > 1 && value.startsWith('0') || value.any { it !in '0'..'9' }) return null
            return value.toULongOrNull()
        }

        // As on desktop, only the release tag may have a leading 'v'.
        fun parse(value: String): AppSemVer? {
            val parts = value.substringBefore('-').split('.', limit = 4)
            if (parts.size != 3) return null
            val core = parts.map { number(it) ?: return null }
            val pre = if ('-' in value) value.substringAfter('-').split('.') else emptyList()
            for (part in pre) {
                if (!identifier.matches(part) || part.all(Char::isDigit) && number(part) == null) return null
            }
            return AppSemVer(core, pre)
        }
    }

    override fun compareTo(other: AppSemVer): Int {
        for (i in core.indices) {
            val order = core[i].compareTo(other.core[i])
            if (order != 0) return order
        }
        if (stable || other.stable) return stable.compareTo(other.stable)
        for (i in 0 until minOf(pre.size, other.pre.size)) {
            val a = number(pre[i])
            val b = number(other.pre[i])
            val order = when {
                a == null && b == null -> pre[i].compareTo(other.pre[i])
                a == null -> 1
                b == null -> -1
                else -> a.compareTo(b)
            }
            if (order != 0) return order
        }
        return pre.size.compareTo(other.pre.size)
    }
}

internal fun validateUpdateUrl(url: String): Boolean {
    if (!url.startsWith("https://") || url.any { it.isWhitespace() || it.isISOControl() || it == '\\' }) return false
    val uri = try { URI(url) } catch (_: URISyntaxException) { return false }
    val host = uri.host?.lowercase() ?: return false
    if (uri.rawUserInfo != null || !uri.rawAuthority.removeSuffix(":443").equals(host, ignoreCase = true)) return false
    if (host.split('.').any { it.isEmpty() || it.any { c -> c !in 'a'..'z' && c !in '0'..'9' && c != '-' } }) return false
    return host == "api.github.com" || host == "github.com" || host.endsWith(".githubusercontent.com")
}

private val filename = Regex("[A-Za-z0-9][A-Za-z0-9._+-]{0,199}")
private val reservedStem = Regex("CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9]", RegexOption.IGNORE_CASE)
private fun safeName(name: String) = filename.matches(name) && ".." !in name && !name.endsWith('.') &&
    !reservedStem.matches(name.substringBefore('.'))

private val sha256Hex = Regex("[0-9a-fA-F]{64}")

private fun MutableMap<String, String>.record(name: String, hash: String) {
    if (!safeName(name) || !sha256Hex.matches(hash)) return
    val hex = hash.lowercase()
    // Keep conflicts distinct from missing entries. Never resolve one by line order or fallback.
    this[name] = if (this[name]?.let { it != hex } == true) "" else hex
}

internal fun parseSha256Sums(text: String): Map<String, String> = buildMap {
    for (line in text.lineSequence()) {
        if (line.length > 66 && (line.startsWith("  ", 64) || line.startsWith(" *", 64))) {
            record(line.substring(66), line.substring(0, 64))
        }
    }
}

internal fun parseBuildInfoAndroidHashes(json: String): Map<String, String> {
    val info = try { JSONObject(json) } catch (_: JSONException) { return emptyMap() }
    val packages = info.optJSONObject("builds")?.optJSONObject("android")?.optJSONArray("packages") ?: return emptyMap()
    return buildMap {
        for (i in 0 until packages.length()) {
            val item = packages.optJSONObject(i) ?: continue
            record(item.opt("name") as? String ?: continue, item.opt("sha256") as? String ?: continue)
        }
    }
}

internal data class UpdateAsset(val name: String, val size: Long, val downloadUrl: String)

private val otherAbi = Regex(
    "(^|[._-])(x86|x64|amd64|i[3-6]86|armeabi|armv7a?|arm32|mips(?:64)?|riscv64)([._-]|$)", RegexOption.IGNORE_CASE,
)

internal fun selectAndroidApkAsset(
    assets: List<UpdateAsset>,
    supportedAbis: List<String>,
    version: String? = null,
): UpdateAsset? {
    if ("arm64-v8a" !in supportedAbis) return null
    val apks = assets.filter {
        safeName(it.name) && it.size in 1..MAX_APK && it.name.endsWith(".apk") && !otherAbi.containsMatchIn(it.name)
    }
    return apks.firstOrNull { version != null && it.name == "paneferry-v$version-android-arm64-v8a.apk" }
        ?: apks.firstOrNull { it.name.endsWith("-android-arm64-v8a.apk") }
        ?: apks.firstOrNull { it.name.endsWith("-arm64-v8a.apk") }
        ?: apks.firstOrNull()
}

internal class UpdateCheckResult(
    val currentVersion: String,
    val latestVersion: String = currentVersion,
    val releaseUrl: String = LATEST_RELEASE_PAGE,
    val releaseNotes: String = "",
    val updateAvailable: Boolean = false,
    val asset: UpdateAsset? = null,
    val expectedSha256: String? = null,
) {
    val canDownload = updateAvailable && asset != null && expectedSha256 != null && sha256Hex.matches(expectedSha256)
}

private suspend fun InputStream.readChunks(limit: Long, consume: suspend (ByteArray, Int) -> Unit): Long {
    val buffer = ByteArray(32 * 1024)
    var total = 0L
    while (true) {
        coroutineContext.ensureActive()
        val count = read(buffer)
        if (count == -1) return total
        total += count
        if (total > limit) throw UpdateException("更新文件超过大小限制，已停止下载。")
        consume(buffer, count)
    }
}

private fun MessageDigest.hex() = digest().joinToString("") { "%02x".format(it) }

internal suspend fun verifyFileSha256(file: File, expectedHex: String): Boolean {
    val path = file.toPath()
    if (!sha256Hex.matches(expectedHex) || !Files.isRegularFile(path, NOFOLLOW_LINKS)) return false
    val before = Files.readAttributes(path, BasicFileAttributes::class.java, NOFOLLOW_LINKS)
    if (!before.isRegularFile || before.size() > MAX_APK) return false
    val digest = MessageDigest.getInstance("SHA-256")
    Files.newInputStream(path, NOFOLLOW_LINKS).use { input ->
        input.readChunks(MAX_APK) { bytes, count -> digest.update(bytes, 0, count) }
    }
    val after = Files.readAttributes(path, BasicFileAttributes::class.java, NOFOLLOW_LINKS)
    return after.isRegularFile && before.fileKey() == after.fileKey() && before.size() == after.size() &&
        before.lastModifiedTime() == after.lastModifiedTime() && digest.hex().equals(expectedHex, ignoreCase = true)
}

// A transport opens exactly one hop. Redirect policy, size limits and headers apply equally to test connections.
internal fun interface UpdateTransport {
    fun open(url: URL): HttpURLConnection
}

internal class AppUpdater(
    private val transport: UpdateTransport = UpdateTransport { it.openConnection() as HttpURLConnection },
) {
    private val operation = Mutex()
    private var checked: UpdateCheckResult? = null

    private suspend fun <T> fetch(
        url: String,
        version: String,
        limit: Long,
        consume: suspend (InputStream) -> T,
    ): T = coroutineScope {
        var next = url
        for (hop in 0..5) {
            coroutineContext.ensureActive()
            if (!validateUpdateUrl(next)) throw UpdateException(INVALID_URL)
            val connection = transport.open(URL(next))
            // A stalled socket cannot observe ensureActive(). Disconnect on the IO dispatcher
            // as soon as the operation is cancelled, even while the reader is blocked.
            val closer = launch(start = CoroutineStart.UNDISPATCHED) {
                try { awaitCancellation() } finally { connection.disconnect() }
            }
            try {
                connection.instanceFollowRedirects = false
                connection.connectTimeout = 10_000
                connection.readTimeout = 20_000
                connection.useCaches = false
                connection.setRequestProperty("User-Agent", "PaneFerry-Android/$version")
                if (url == API) connection.setRequestProperty("Accept", "application/vnd.github+json")
                when (connection.responseCode) {
                    301, 302, 303, 307, 308 -> next = connection.getHeaderField("Location") ?: throw UpdateException(INVALID_URL)
                    200 -> {
                        if (connection.contentLengthLong > limit) throw UpdateException("更新文件超过大小限制，已停止下载。")
                        return@coroutineScope connection.inputStream.use { consume(it) }
                    }
                    403, 429 -> throw UpdateException("GitHub 请求次数受限，请稍后重试。")
                    404 -> throw UpdateException("找不到发布版本或安装包，请重新检查更新。")
                    else -> throw UpdateException("无法从 GitHub 获取更新，请稍后重试。")
                }
            } catch (e: IOException) {
                coroutineContext.ensureActive()
                throw e
            } finally {
                closer.cancelAndJoin()
            }
        }
        throw UpdateException("更新地址重定向次数过多。")
    }

    private suspend fun metadata(url: String, version: String, limit: Long) = fetch(url, version, limit) { input ->
        val output = ByteArrayOutputStream()
        input.readChunks(limit) { bytes, count -> output.write(bytes, 0, count) }
        output.toByteArray().decodeToString(throwOnInvalidSequence = true)
    }

    private suspend fun expectedHash(assets: List<UpdateAsset>, name: String, current: String): String? {
        for ((manifest, limit) in listOf("SHA256SUMS" to 65536L, "BUILD-INFO.json" to 262144L)) {
            val asset = assets.firstOrNull { it.name == manifest } ?: continue
            if (asset.size !in 1..limit) return null
            val text = metadata(asset.downloadUrl, current, limit)
            val hashes = if (manifest == "SHA256SUMS") parseSha256Sums(text) else parseBuildInfoAndroidHashes(text)
            val hash = hashes[name] ?: continue
            return hash.takeIf(sha256Hex::matches)
        }
        return null
    }

    suspend fun checkForUpdates(currentVersion: String, supportedAbis: List<String>): UpdateCheckResult =
        withContext(Dispatchers.IO) {
            operation.withLock {
                checked = null
                val current = AppSemVer.parse(currentVersion) ?: throw UpdateException("当前版本号格式无效。")
                val json = metadata(API, currentVersion, 1024L * 1024)
                val release = try { JSONObject(json) } catch (_: JSONException) { throw UpdateException(INVALID_RELEASE) }
                val draft = release.opt("draft") as? Boolean ?: throw UpdateException(INVALID_RELEASE)
                val prerelease = release.opt("prerelease") as? Boolean ?: throw UpdateException(INVALID_RELEASE)
                if (draft || prerelease) return@withLock UpdateCheckResult(currentVersion)
                val tag = release.opt("tag_name") as? String ?: throw UpdateException(INVALID_RELEASE)
                val version = tag.removePrefix("v")
                val latest = AppSemVer.parse(version) ?: throw UpdateException("发布版本号格式无效。")
                if (!latest.stable) return@withLock UpdateCheckResult(currentVersion)
                // A checked tag determines the browser target. Ignore any html_url supplied by the response.
                val page = "$RELEASES/tag/$tag"
                if (latest <= current) return@withLock UpdateCheckResult(currentVersion, version, page)
                val array = release.optJSONArray("assets") ?: throw UpdateException(INVALID_RELEASE)
                val assets = (0 until array.length()).mapNotNull { i ->
                    val item = array.optJSONObject(i) ?: return@mapNotNull null
                    val name = item.opt("name") as? String ?: return@mapNotNull null
                    val size = (item.opt("size") as? Number)?.toString()?.toLongOrNull() ?: return@mapNotNull null
                    val url = item.opt("browser_download_url") as? String ?: return@mapNotNull null
                    UpdateAsset(name, size, url)
                }
                val apk = selectAndroidApkAsset(assets, supportedAbis, version)
                val hash = apk?.let {
                    if (!validateUpdateUrl(it.downloadUrl)) throw UpdateException(INVALID_URL)
                    expectedHash(assets, it.name, currentVersion)
                }
                UpdateCheckResult(currentVersion, version, page, (release.opt("body") as? String).orEmpty(),
                    updateAvailable = true, asset = apk, expectedSha256 = hash).also { checked = it }
            }
        }

    // Download and installer always use the same immutable result from this updater's last successful check.
    private fun checkedApk(info: UpdateCheckResult, targetDir: File): File {
        if (checked !== info || !info.canDownload) throw UpdateException("没有可校验的安装包，请重新检查更新。")
        val directory = File(targetDir, info.latestVersion)
        for (dir in listOf(targetDir, directory)) {
            if (!dir.mkdir() && !Files.isDirectory(dir.toPath(), NOFOLLOW_LINKS)) {
                throw UpdateException("无法创建更新缓存，请检查存储空间。")
            }
        }
        return File(directory, checkNotNull(info.asset).name)
    }

    private fun cleanOldVersions(root: File, version: String) {
        for (dir in root.listFiles().orEmpty()) {
            if (dir.name == version || AppSemVer.parse(dir.name)?.stable != true ||
                !Files.isDirectory(dir.toPath(), NOFOLLOW_LINKS)) continue
            for (old in dir.listFiles().orEmpty()) {
                if (old.name.removeSuffix(".part").endsWith(".apk") && Files.isRegularFile(old.toPath(), NOFOLLOW_LINKS)) {
                    old.delete()
                }
            }
            dir.delete() // Only removes an empty directory.
        }
    }

    suspend fun downloadVerifiedApk(
        info: UpdateCheckResult,
        targetDir: File,
        onProgress: suspend (Long) -> Unit = {},
    ): File = withContext(Dispatchers.IO) {
        operation.withLock {
            val file = checkedApk(info, targetDir)
            val asset = checkNotNull(info.asset)
            val hash = checkNotNull(info.expectedSha256)
            cleanOldVersions(targetDir, info.latestVersion)
            val part = File(file.parentFile, "${file.name}.part")
            Files.deleteIfExists(part.toPath())
            if (Files.isRegularFile(file.toPath(), NOFOLLOW_LINKS)) {
                onProgress(asset.size)
                if (file.length() == asset.size && verifyFileSha256(file, hash)) return@withLock file
                Files.delete(file.toPath())
            }
            onProgress(0)
            val digest = MessageDigest.getInstance("SHA-256")
            try {
                var downloaded = 0L
                Files.newOutputStream(part.toPath(), CREATE_NEW).use { output ->
                    fetch(asset.downloadUrl, info.currentVersion, asset.size) { input ->
                        input.readChunks(asset.size) { bytes, count ->
                            output.write(bytes, 0, count)
                            digest.update(bytes, 0, count)
                            downloaded += count
                            onProgress(downloaded)
                        }
                    }
                }
                coroutineContext.ensureActive()
                if (downloaded != asset.size || digest.hex() != hash) throw UpdateException(MISMATCH)
                Files.move(part.toPath(), file.toPath(), ATOMIC_MOVE)
                if (!verifyFileSha256(file, hash)) {
                    file.delete()
                    throw UpdateException(MISMATCH)
                }
                file
            } finally {
                part.delete()
            }
        }
    }

    suspend fun verifyForInstall(info: UpdateCheckResult, targetDir: File): File = withContext(Dispatchers.IO) {
        operation.withLock {
            val file = checkedApk(info, targetDir)
            if (!verifyFileSha256(file, checkNotNull(info.expectedSha256))) {
                throw UpdateException("安装包已丢失或被替换，请重新下载。")
            }
            file
        }
    }
}
