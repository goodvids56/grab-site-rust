package com.grabsite.rust

import android.database.Cursor
import android.database.MatrixCursor
import android.os.CancellationSignal
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.provider.DocumentsContract.Root
import android.provider.DocumentsProvider
import android.webkit.MimeTypeMap
import java.io.File
import java.io.FileNotFoundException

/**
 * Shows the crawl directories in Android's Files app and in file pickers, to
 * copy WARCs elsewhere, edit a crawl's control files, or delete crawls.
 *
 * A document's id is its path under the crawls directory, starting with "/".
 */
class CrawlsProvider : DocumentsProvider() {
	private val base get() = GrabSite.crawlsDir(context!!).canonicalFile

	override fun onCreate() = true

	override fun queryRoots(projection: Array<String>?): Cursor {
		val cursor = MatrixCursor(projection ?: ROOT_COLUMNS)
		base.mkdirs()
		cursor.newRow()
			.add(Root.COLUMN_ROOT_ID, ROOT_ID)
			.add(Root.COLUMN_DOCUMENT_ID, "/")
			.add(Root.COLUMN_TITLE, context!!.getString(R.string.app_name))
			.add(Root.COLUMN_SUMMARY, context!!.getString(R.string.provider_summary))
			.add(Root.COLUMN_ICON, R.drawable.ic_launcher)
			.add(Root.COLUMN_FLAGS, Root.FLAG_LOCAL_ONLY or Root.FLAG_SUPPORTS_IS_CHILD)
		return cursor
	}

	override fun queryDocument(id: String, projection: Array<String>?): Cursor =
		MatrixCursor(projection ?: DOCUMENT_COLUMNS).apply { addFile(file(id)) }

	override fun queryChildDocuments(id: String, projection: Array<String>?, sortOrder: String?): Cursor {
		val cursor = MatrixCursor(projection ?: DOCUMENT_COLUMNS)
		file(id).listFiles()?.forEach { cursor.addFile(it) }
		cursor.setNotificationUri(context!!.contentResolver, childrenUri(id))
		return cursor
	}

	override fun openDocument(id: String, mode: String, signal: CancellationSignal?): ParcelFileDescriptor =
		ParcelFileDescriptor.open(file(id), ParcelFileDescriptor.parseMode(mode))

	override fun deleteDocument(id: String) {
		val file = file(id)
		if (file == base || !file.deleteRecursively()) throw FileNotFoundException("Cannot delete $id")
		revokeDocumentPermission(id)
		context!!.contentResolver.notifyChange(childrenUri(id(file.parentFile!!)), null)
	}

	override fun isChildDocument(parentId: String, id: String) = file(id).startsWith(file(parentId))

	private fun childrenUri(id: String) =
		DocumentsContract.buildChildDocumentsUri("${context!!.packageName}.crawls", id)

	/** The file with this id, which must be in the crawls directory. */
	private fun file(id: String): File {
		val file = File(base, id).canonicalFile
		if (!file.startsWith(base) || !file.exists()) throw FileNotFoundException("No document $id")
		return file
	}

	private fun id(file: File) = "/" + file.relativeTo(base).path

	private fun MatrixCursor.addFile(file: File) {
		val isBase = file == base
		var flags = 0
		if (!isBase) flags = flags or Document.FLAG_SUPPORTS_DELETE
		if (file.isFile) flags = flags or Document.FLAG_SUPPORTS_WRITE
		newRow()
			.add(Document.COLUMN_DOCUMENT_ID, id(file))
			.add(Document.COLUMN_DISPLAY_NAME, if (isBase) context!!.getString(R.string.app_name) else file.name)
			.add(Document.COLUMN_MIME_TYPE, mimeType(file))
			.add(Document.COLUMN_SIZE, file.length())
			.add(Document.COLUMN_LAST_MODIFIED, file.lastModified())
			.add(Document.COLUMN_FLAGS, flags)
	}

	private fun mimeType(file: File) = when {
		file.isDirectory -> Document.MIME_TYPE_DIR
		// Control files, such as ignores and delay.
		file.extension.isEmpty() || file.extension == "log" -> "text/plain"
		else -> MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension) ?: "application/octet-stream"
	}

	companion object {
		const val ROOT_ID = "crawls"

		private val ROOT_COLUMNS = arrayOf(
			Root.COLUMN_ROOT_ID,
			Root.COLUMN_DOCUMENT_ID,
			Root.COLUMN_TITLE,
			Root.COLUMN_SUMMARY,
			Root.COLUMN_ICON,
			Root.COLUMN_FLAGS,
		)
		private val DOCUMENT_COLUMNS = arrayOf(
			Document.COLUMN_DOCUMENT_ID,
			Document.COLUMN_DISPLAY_NAME,
			Document.COLUMN_MIME_TYPE,
			Document.COLUMN_SIZE,
			Document.COLUMN_LAST_MODIFIED,
			Document.COLUMN_FLAGS,
		)
	}
}
