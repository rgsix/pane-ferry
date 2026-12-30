package io.lanremoteapp.android

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.URL
import java.nio.file.Files
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class AppUpdaterTest {
    @get:Rule val temp = TemporaryFolder()

    private companion object {
        const val API = "https://api.github.com/repos/rgsix/pane-ferry/releases/latest"
        const val RELEASES = "https://github.com/rgsix/pane-ferry/releases"
        const val BASE = "$RELEASES/download/v0.2.0"
        const val APK = "paneferry-v0.2.0-android-arm64-v8a.apk"
        const val SUMS = "SHA256SUMS"
        const val BUILD = "BUILD-INFO.json"
        const val PUBLISHED_HASH = "745235baa5167c12d8d86efb0a4a7ad8354d40d01dfb21e960a79197a3f29137"
        // A deterministic multi-buffer body for the offline HTTP and disk tests.
        val payload = ByteArray(102400) { it.toByte() }
        const val HASH = "27783e87963a4efb6829b531c9ba57b44f45797f6770bd637fbf0d807cbdbae0"
        val abis = listOf("arm64-v8a", "armeabi-v7a")

        fun buildInfo(hash: String) = """{"version":"0.2.0","builds":{
            "linux":{"packages":[{"name":"linux.deb","sha256":"$HASH"}]},
            "android":{"packages":[{"name":"$APK","size":102400,"sha256":"$hash"}]}
        }}"""
        fun asset(name: String, size: Int) = JSONObject().put("name", name).put("size", size)
            .put("browser_download_url", "$BASE/$name")
    }

    private class Reply(
        val body: ByteArray = byteArrayOf(),
        val location: String? = null,
        val status: Int = if (location == null) 200 else 302,
        val length: Long = -1,
        val stream: InputStream? = null,
    )

    private class Fake : UpdateTransport {
        val assets = JSONArray().put(asset(APK, payload.size)).put(asset(SUMS, 99)).put(asset(BUILD, 512))
        val release = JSONObject().put("tag_name", "v0.2.0").put("draft", false).put("prerelease", false)
            .put("body", "## 更新说明").put("html_url", "https://evil.example/fake").put("assets", assets)
        val replies = mutableMapOf(
            "$BASE/$SUMS" to Reply("$HASH  $APK\n".toByteArray()),
            "$BASE/$BUILD" to Reply(buildInfo(HASH).toByteArray()),
            "$BASE/$APK" to Reply(payload),
        )
        val opened = mutableListOf<HttpURLConnection>()
        var closed = 0
        val urls get() = opened.map { it.url.toString() }

        override fun open(url: URL): HttpURLConnection {
            val reply = replies[url.toString()] ?: if (url.toString() == API) Reply(release.toString().toByteArray())
                else throw AssertionError("Unexpected network request to $url")
            return object : HttpURLConnection(url) {
                override fun connect() = Unit
                override fun usingProxy() = false
                override fun disconnect() {
                    reply.stream?.close()
                    closed++
                }
                override fun getResponseCode() = reply.status
                override fun getHeaderField(name: String) = if (name == "Location") reply.location else null
                override fun getContentLengthLong() = reply.length
                override fun getInputStream() = reply.stream ?: reply.body.inputStream()
            }.also { opened += it }
        }
    }

    private val fake = Fake()
    private val updater = AppUpdater(fake)
    private val cache get() = File(temp.root, "updates")
    private val apk get() = File(cache, "0.2.0/$APK")
    private val part get() = File(cache, "0.2.0/$APK.part")
    private suspend fun checkRelease() = updater.checkForUpdates("0.1.9", abis)

    private suspend fun rejected(block: suspend () -> Unit) {
        try {
            block()
            fail("Expected update rejection")
        } catch (e: UpdateException) {
            assertFalse(e.message.isNullOrBlank())
        }
    }

    @Test fun strictVersionPrecedence() {
        val versions = listOf("0.2.0", "0.2.1", "0.3.0-1", "0.3.0-alpha", "0.3.0-rc", "0.3.0-rc.1",
            "0.3.0-rc.10", "0.3.0", "1.0.0", "10.0.0").map { checkNotNull(AppSemVer.parse(it)) }
        assertTrue(versions.zipWithNext().all { (a, b) -> a < b })
        assertEquals(0, versions.first().compareTo(AppSemVer.parse("0.2.0")!!))
        for (invalid in listOf("", "v0.2.0", "1.2", "1.2.3.4", "1.02.0", " 1.2.3", "+1.2.3", "0.2.-1",
            "1.2.3-", "1.2.3-a..b", "1.2.3-rc.01", "1.2.3-rc/3", "1.2.3+meta", "18446744073709551616.1.0")) {
            assertNull(invalid, AppSemVer.parse(invalid))
        }
    }

    @Test fun releaseManifestsMatchExactFilenamesAndOnlyAndroidPackages() {
        val sums = "${PUBLISHED_HASH.uppercase()}  $APK\r\n$HASH *other.apk\n$HASH  ../unsafe\nabc  bad.apk"
        assertEquals(mapOf(APK to PUBLISHED_HASH, "other.apk" to HASH), parseSha256Sums(sums))
        assertEquals(mapOf(APK to PUBLISHED_HASH), parseBuildInfoAndroidHashes(buildInfo(PUBLISHED_HASH)))
        assertTrue(parseBuildInfoAndroidHashes("invalid").isEmpty())
        assertTrue(parseBuildInfoAndroidHashes(buildInfo("a".repeat(63))).isEmpty())
        assertTrue(parseSha256Sums("${HASH}0  $APK\n${"z".repeat(64)}  $APK").isEmpty())
        assertTrue(parseSha256Sums("$HASH  $APK\n$PUBLISHED_HASH  $APK\n$HASH  $APK")[APK].isNullOrEmpty())
    }

    @Test fun compatibleCleanAssetWinsOverGenericApks() {
        fun candidate(name: String, size: Long = 100) = UpdateAsset(name, size, "$BASE/$name")
        val proper = candidate(APK)
        val generic = candidate("app.apk")
        val arm = candidate("app-arm64-v8a.apk")
        assertEquals(proper, selectAndroidApkAsset(listOf(generic, arm, proper), abis))
        assertEquals(arm, selectAndroidApkAsset(listOf(generic, arm), abis))
        assertEquals(generic, selectAndroidApkAsset(listOf(generic), abis))
        assertNull(selectAndroidApkAsset(listOf(proper, generic), listOf("x86_64")))
        for (name in listOf("../$APK", "a/b.apk", "a\\b.apk", "a..b.apk", "a\u0000.apk", "a\n.apk", "a\u007f.apk",
            "a b.apk", ".bad.apk", "NUL.apk", "a.apk.zip", "app-x86.apk", "app-x86_64.apk", "app-armeabi-v7a.apk")) {
            assertNull(name, selectAndroidApkAsset(listOf(candidate(name)), abis))
        }
        val max = 256L * 1024 * 1024
        assertEquals(max, selectAndroidApkAsset(listOf(candidate(APK, max)), abis)?.size)
        for (size in listOf(0L, -1L, max + 1)) assertNull(selectAndroidApkAsset(listOf(candidate(APK, size)), abis))
    }

    @Test fun strictGitHubAuthority() {
        for (url in listOf("https://api.github.com", "https://github.com:443/x", "https://objects.githubusercontent.com",
            "https://release-assets.githubusercontent.com/a?sig=x%20y", "https://a.b.githubusercontent.com/x")) {
            assertTrue(url, validateUpdateUrl(url))
        }
        for (url in listOf("http://github.com", "https://github.com.attacker.test", "https://evilgithubusercontent.com",
            "https://githubusercontent.com", "https://@github.com/", "https://user:secret@github.com/",
            "https://github.com:444/", "https://github.com/a b", "https://github.com/a\nb", "https://github.com/\u0000",
            "https://github.com\\@evil.test", "https://%67ithub.com", "https://.githubusercontent.com", "//github.com/x")) {
            assertFalse(url, validateUpdateUrl(url))
        }
    }

    @Test fun onlyExplicitChecksOfNewStableVersionsFetchHashes() = runBlocking {
        assertTrue(fake.opened.isEmpty())
        assertFalse(updater.checkForUpdates("0.2.0", abis).updateAvailable)
        assertFalse(updater.checkForUpdates("0.3.0", abis).updateAvailable)
        for (flag in listOf("draft", "prerelease")) {
            fake.release.put(flag, true)
            assertFalse(checkRelease().updateAvailable)
            fake.release.put(flag, false)
        }
        fake.release.put("tag_name", "v0.3.0-rc.1")
        assertFalse(checkRelease().updateAvailable)
        fake.release.put("tag_name", "v0.3.0/../bad")
        rejected { checkRelease() }
        assertEquals(List(6) { API }, fake.urls)
        fake.release.put("tag_name", "v0.2.0")
        val info = updater.checkForUpdates("0.2.0-rc.1", abis)
        assertTrue(info.updateAvailable && info.canDownload)
        assertEquals("$RELEASES/tag/v0.2.0", info.releaseUrl)
        assertEquals("## 更新说明", info.releaseNotes)
        assertEquals(HASH, info.expectedSha256)
        assertEquals("$BASE/$SUMS", fake.urls.last())
        assertFalse(fake.urls.contains("$BASE/$BUILD"))
        assertEquals("application/vnd.github+json", fake.opened.first().getRequestProperty("Accept"))
        for (connection in fake.opened) {
            assertFalse(connection.instanceFollowRedirects)
            assertEquals(10_000, connection.connectTimeout)
            assertEquals(20_000, connection.readTimeout)
        }
        assertEquals("PaneFerry-Android/0.2.0-rc.1", fake.opened.last().getRequestProperty("User-Agent"))
        assertEquals(fake.urls.size, fake.closed)
    }

    @Test fun fallbackOrBrowserOnlyWhenDigestIsUnavailable() = runBlocking {
        fake.replies["$BASE/$SUMS"] = Reply("$HASH  other.apk".toByteArray())
        assertEquals(HASH, checkRelease().expectedSha256)
        assertEquals(listOf(API, "$BASE/$SUMS", "$BASE/$BUILD"), fake.urls)
        fake.assets.remove(1)
        assertTrue(checkRelease().canDownload)
        fake.replies["$BASE/$BUILD"] = Reply(buildInfo("x".repeat(64)).toByteArray())
        val disabled = checkRelease()
        assertTrue(disabled.updateAvailable)
        assertFalse(disabled.canDownload)
        assertEquals("$RELEASES/tag/v0.2.0", disabled.releaseUrl)
        rejected { updater.downloadVerifiedApk(disabled, cache) }
        rejected { updater.verifyForInstall(disabled, cache) }
        fake.assets.remove(1)
        assertFalse(checkRelease().canDownload)
        assertFalse(fake.urls.contains("$BASE/$APK"))
    }

    @Test fun conflictsAndOversizeManifestsCannotEnableDownloads() = runBlocking {
        fake.replies["$BASE/$SUMS"] = Reply("$HASH  $APK\n$PUBLISHED_HASH  $APK".toByteArray())
        assertFalse(checkRelease().canDownload)
        fake.assets.getJSONObject(1).put("size", 65537)
        assertFalse(checkRelease().canDownload)
        fake.assets.remove(1)
        fake.assets.getJSONObject(1).put("size", 262145)
        assertFalse(checkRelease().canDownload)
        assertEquals(listOf(API, "$BASE/$SUMS", API, API), fake.urls)
    }

    @Test fun actualMetadataSizeIsBoundedEvenWithoutContentLength() = runBlocking {
        fake.replies["$BASE/$SUMS"] = Reply(ByteArray(65537))
        rejected { checkRelease() }
        fake.assets.remove(1)
        fake.replies["$BASE/$BUILD"] = Reply(ByteArray(262145))
        rejected { checkRelease() }
        fake.replies[API] = Reply(ByteArray(1024 * 1024 + 1))
        rejected { checkRelease() }
        assertEquals(fake.urls.size, fake.closed)
    }

    @Test fun everyRedirectIsCheckedBeforeOpeningAndChainsAreBounded() = runBlocking {
        val cdn = "https://objects.githubusercontent.com/data"
        fake.replies["$BASE/$SUMS"] = Reply(location = cdn)
        for (bad in listOf("http://github.com/file", "https://other.test", "https://u@github.com/file")) {
            fake.replies[cdn] = Reply(location = bad, status = 307)
            rejected { checkRelease() }
            assertEquals(cdn, fake.urls.last())
        }
        for (i in 0..3) fake.replies["$cdn$i"] = Reply(location = "$cdn${i + 1}", status = 308)
        fake.replies[cdn] = Reply(location = "${cdn}1")
        fake.replies["${cdn}4"] = Reply("$HASH  $APK".toByteArray())
        assertTrue(checkRelease().canDownload)
        fake.replies["${cdn}4"] = Reply(location = "${cdn}5")
        rejected { checkRelease() }
        assertEquals("${cdn}4", fake.urls.last())
        assertEquals(fake.urls.size, fake.closed)
    }

    @Test fun forgedOrSupersededResultsNeverStartADownload() = runBlocking {
        val info = checkRelease()
        val forged = UpdateCheckResult("0.1.9", "0.2.0", updateAvailable = true,
            asset = info.asset!!.copy(downloadUrl = "https://github.com/other.apk"), expectedSha256 = HASH)
        rejected { updater.downloadVerifiedApk(forged, cache) }
        fake.assets.getJSONObject(0).put("browser_download_url", "https://other.test/file")
        rejected { checkRelease() }
        rejected { updater.downloadVerifiedApk(info, cache) }
        assertEquals(listOf(API, "$BASE/$SUMS", API), fake.urls)
    }

    @Test fun downloadRechecksCacheCleansOldFilesAndRevalidatesBeforeHandoff() = runBlocking {
        val info = checkRelease()
        val old = File(cache, "0.1.8/old.apk")
        old.parentFile!!.mkdirs()
        old.writeText("old")
        val unrelated = File(cache, "keep.txt").apply { writeText("untouched") }
        val progress = mutableListOf<Long>()
        assertEquals(apk, updater.downloadVerifiedApk(info, cache) { progress += it })
        assertEquals(listOf(0L, 32768L, 65536L, 98304L, payload.size.toLong()), progress)
        assertFalse(part.exists())
        assertFalse(old.exists())
        assertTrue(unrelated.exists())
        assertTrue(verifyFileSha256(apk, HASH.uppercase()))
        assertFalse(verifyFileSha256(apk, "invalid"))
        assertArrayEquals(payload, apk.readBytes())
        assertEquals(apk, updater.downloadVerifiedApk(info, cache))
        assertEquals(apk, updater.verifyForInstall(info, cache))
        assertEquals(1, fake.urls.count { it == "$BASE/$APK" })
        apk.writeBytes(ByteArray(payload.size))
        rejected { updater.verifyForInstall(info, cache) }
        assertEquals(apk, updater.downloadVerifiedApk(info, cache))
        assertEquals(2, fake.urls.count { it == "$BASE/$APK" })
        assertTrue(verifyFileSha256(apk, HASH))
    }

    @Test fun badDigestTruncationOverflowOrUnsafeRedirectNeverPublishAnApk() = runBlocking {
        val info = checkRelease()
        for (reply in listOf(Reply(ByteArray(payload.size)), Reply(payload.copyOf(32)), Reply(payload + 1.toByte()),
            Reply(payload, length = 256L * 1024 * 1024 + 1), Reply(location = "https://evil.test/a.apk"), Reply(status = 404))) {
            fake.replies["$BASE/$APK"] = reply
            rejected { updater.downloadVerifiedApk(info, cache) }
            assertFalse(apk.exists())
            assertFalse(part.exists())
        }
        assertEquals(fake.urls.size, fake.closed)
    }

    @Test fun cancellationCleansPartialBeforeRetry() = runBlocking {
        val info = checkRelease()
        val started = CompletableDeferred<Unit>()
        val job = launch {
            updater.downloadVerifiedApk(info, cache) { bytes ->
                if (bytes > 0) {
                    started.complete(Unit)
                    awaitCancellation()
                }
            }
        }
        withTimeout(5000) { started.await() }
        assertTrue(part.length() > 0)
        job.cancelAndJoin()
        assertFalse(part.exists())
        assertFalse(apk.exists())
        assertEquals(fake.opened.size, fake.closed)
        assertEquals(apk, updater.downloadVerifiedApk(info, cache))
    }

    @Test fun cancelDisconnectsEvenWhileBlockedInRead() = runBlocking {
        val info = checkRelease()
        val reading = CompletableDeferred<Unit>()
        val closed = CountDownLatch(1)
        fake.replies["$BASE/$APK"] = Reply(stream = object : InputStream() {
            override fun read(): Int {
                reading.complete(Unit)
                assertTrue("Connection not disconnected", closed.await(5, TimeUnit.SECONDS))
                throw IOException("Disconnected")
            }
            override fun close() = closed.countDown()
        })
        val job = launch { updater.downloadVerifiedApk(info, cache) }
        withTimeout(5000) { reading.await() }
        job.cancelAndJoin()
        assertFalse(part.exists())
        assertFalse(apk.exists())
        assertEquals(fake.opened.size, fake.closed)
    }

    @Test fun diskContentsAreRecheckedAfterStreamingDigestMatches() = runBlocking {
        val info = checkRelease()
        rejected {
            updater.downloadVerifiedApk(info, cache) {
                if (it == payload.size.toLong()) part.writeBytes(ByteArray(payload.size))
            }
        }
        assertFalse(part.exists())
        assertFalse(apk.exists())
    }

    @Test fun cacheCleanupAndInstallerNeverFollowSymlinks() = runBlocking {
        val info = checkRelease()
        val outside = temp.newFolder("unrelated")
        val external = File(outside, APK).apply { writeBytes(payload) }
        cache.mkdir()
        Files.createSymbolicLink(File(cache, "0.1.8").toPath(), outside.toPath())
        val current = Files.createSymbolicLink(apk.parentFile!!.toPath(), outside.toPath())
        rejected { updater.downloadVerifiedApk(info, cache) }
        Files.delete(current)
        updater.downloadVerifiedApk(info, cache)
        assertTrue(external.exists())
        apk.delete()
        Files.createSymbolicLink(apk.toPath(), external.toPath())
        rejected { updater.verifyForInstall(info, cache) }
    }
}
