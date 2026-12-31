package io.github.rippelz.rustudio;

import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import android.provider.DocumentsContract.Root;
import android.provider.DocumentsProvider;
import android.webkit.MimeTypeMap;

import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.Arrays;
import java.util.Comparator;
import java.util.Locale;

/**
 * Exposes Rustudio's user-facing folders (Addons, Plugins, AutoSaves, Logs,
 * Screenshots, Exports) directly inside Android's system Files app via the
 * Storage Access Framework (SAF), without fighting Android 11+ Scoped Storage
 * restrictions on {@code Android/data/}.
 *
 * Internal app state (caches, settings JSONs, auth/session stores, downloaded
 * Studio content) remains private and is never exposed through this provider.
 */
public class RustudioDocumentsProvider extends DocumentsProvider {
    public static final String AUTHORITY = "io.github.rippelz.rustudio.documents";
    public static final String ROOT_ID = "rustudio";
    public static final String ROOT_DOCUMENT_ID = "root";

    private static final String[] DEFAULT_ROOT_PROJECTION = new String[] {
        Root.COLUMN_ROOT_ID,
        Root.COLUMN_MIME_TYPES,
        Root.COLUMN_FLAGS,
        Root.COLUMN_ICON,
        Root.COLUMN_TITLE,
        Root.COLUMN_SUMMARY,
        Root.COLUMN_DOCUMENT_ID,
        Root.COLUMN_AVAILABLE_BYTES,
    };

    private static final String[] DEFAULT_DOCUMENT_PROJECTION = new String[] {
        Document.COLUMN_DOCUMENT_ID,
        Document.COLUMN_MIME_TYPE,
        Document.COLUMN_DISPLAY_NAME,
        Document.COLUMN_LAST_MODIFIED,
        Document.COLUMN_FLAGS,
        Document.COLUMN_SIZE,
    };

    private static final class Section {
        final String id;
        final String label;

        Section(String id, String label) {
            this.id = id;
            this.label = label;
        }
    }

    private static final Section[] SECTIONS = new Section[] {
        new Section("addons", "Addons"),
        new Section("plugins", "Plugins"),
        new Section("autosaves", "AutoSaves"),
        new Section("logs", "Logs"),
        new Section("screenshots", "Screenshots"),
        new Section("exports", "Exports"),
    };

    @Override
    public boolean onCreate() {
        return true;
    }

    static File sectionDir(Context ctx, String sectionId) {
        File filesDir = ctx.getFilesDir();
        switch (sectionId) {
            case "addons":
                return new File(filesDir, "data/rustudio/addons");
            case "plugins":
                return new File(filesDir, "data/rustudio/Plugins");
            case "autosaves":
                return new File(filesDir, "state/rustudio/AutoSaves");
            case "logs": {
                File ext = ctx.getExternalFilesDir("Logs");
                return ext != null ? ext : new File(filesDir, "logs");
            }
            case "screenshots":
                return new File(filesDir, "screenshots");
            case "exports": {
                File ext = ctx.getExternalFilesDir("Exports");
                return ext != null ? ext : new File(filesDir, "exports");
            }
            default:
                return null;
        }
    }

    private static Section findSection(String id) {
        for (Section s : SECTIONS) {
            if (s.id.equals(id)) {
                return s;
            }
        }
        return null;
    }

    /**
     * Maps a local filesystem path inside one of Rustudio's exposed folders to
     * its {@link DocumentsProvider} document ID, or {@code null} if the path
     * lies outside the exposed folders.
     */
    public static String documentIdForPath(Context ctx, File target) {
        if (ctx == null || target == null) {
            return null;
        }
        String targetCanon = canonicalPath(target);
        if (targetCanon == null) {
            return null;
        }
        for (Section s : SECTIONS) {
            File base = sectionDir(ctx, s.id);
            if (base == null) {
                continue;
            }
            String baseCanon = canonicalPath(base);
            if (baseCanon == null) {
                continue;
            }
            if (targetCanon.equals(baseCanon)) {
                return s.id;
            }
            String prefix = baseCanon.endsWith(File.separator) ? baseCanon : (baseCanon + File.separator);
            if (targetCanon.startsWith(prefix)) {
                String rel = targetCanon.substring(prefix.length()).replace(File.separatorChar, '/');
                if (rel.isEmpty()) {
                    return s.id;
                }
                return s.id + "/" + rel;
            }
        }
        return null;
    }

    private static String canonicalPath(File f) {
        try {
            return f.getCanonicalPath();
        } catch (IOException e) {
            return f.getAbsolutePath();
        }
    }

    private File resolveFile(String documentId) throws FileNotFoundException {
        Context ctx = getContext();
        if (ctx == null || documentId == null || documentId.isEmpty() || ROOT_DOCUMENT_ID.equals(documentId)) {
            throw new FileNotFoundException("Not a filesystem document: " + documentId);
        }
        int slash = documentId.indexOf('/');
        String sectionId = slash < 0 ? documentId : documentId.substring(0, slash);
        String rel = slash < 0 ? "" : documentId.substring(slash + 1);

        File base = sectionDir(ctx, sectionId);
        if (base == null) {
            throw new FileNotFoundException("Unknown section: " + sectionId);
        }
        if (!base.exists()) {
            base.mkdirs();
        }
        if (rel.isEmpty()) {
            return base;
        }
        for (String seg : rel.split("/")) {
            if (seg.isEmpty() || ".".equals(seg) || "..".equals(seg)) {
                throw new FileNotFoundException("Invalid document path: " + documentId);
            }
        }
        File target = new File(base, rel);
        try {
            String baseCanon = base.getCanonicalPath();
            String targetCanon = target.getCanonicalPath();
            String prefix = baseCanon.endsWith(File.separator) ? baseCanon : (baseCanon + File.separator);
            if (!targetCanon.equals(baseCanon) && !targetCanon.startsWith(prefix)) {
                throw new FileNotFoundException("Path escapes section root: " + documentId);
            }
        } catch (IOException e) {
            throw new FileNotFoundException("Could not resolve document: " + documentId);
        }
        return target;
    }

    private static String parentDocIdOf(String documentId) {
        if (documentId == null || ROOT_DOCUMENT_ID.equals(documentId)) {
            return null;
        }
        int slash = documentId.lastIndexOf('/');
        if (slash < 0) {
            return ROOT_DOCUMENT_ID;
        }
        return documentId.substring(0, slash);
    }

    private void notifyChildrenChanged(String parentDocumentId) {
        Context ctx = getContext();
        if (ctx == null || parentDocumentId == null) {
            return;
        }
        Uri uri = DocumentsContract.buildChildDocumentsUri(AUTHORITY, parentDocumentId);
        ctx.getContentResolver().notifyChange(uri, null);
    }

    @Override
    public Cursor queryRoots(String[] projection) {
        Context ctx = getContext();
        MatrixCursor result = new MatrixCursor(
            projection != null ? projection : DEFAULT_ROOT_PROJECTION
        );
        if (ctx == null) {
            return result;
        }
        MatrixCursor.RowBuilder row = result.newRow();
        row.add(Root.COLUMN_ROOT_ID, ROOT_ID);
        row.add(Root.COLUMN_DOCUMENT_ID, ROOT_DOCUMENT_ID);
        row.add(Root.COLUMN_TITLE, "Rustudio");
        row.add(Root.COLUMN_SUMMARY, "Addons, Plugins, AutoSaves, Logs");
        row.add(Root.COLUMN_MIME_TYPES, "*/*");
        row.add(
            Root.COLUMN_FLAGS,
            Root.FLAG_SUPPORTS_CREATE
                | Root.FLAG_LOCAL_ONLY
                | Root.FLAG_SUPPORTS_IS_CHILD
        );
        row.add(Root.COLUMN_ICON, ctx.getApplicationInfo().icon);
        File filesDir = ctx.getFilesDir();
        row.add(Root.COLUMN_AVAILABLE_BYTES, filesDir != null ? filesDir.getUsableSpace() : 0L);
        return result;
    }

    @Override
    public Cursor queryDocument(String documentId, String[] projection) throws FileNotFoundException {
        MatrixCursor result = new MatrixCursor(
            projection != null ? projection : DEFAULT_DOCUMENT_PROJECTION
        );
        if (ROOT_DOCUMENT_ID.equals(documentId)) {
            MatrixCursor.RowBuilder row = result.newRow();
            row.add(Document.COLUMN_DOCUMENT_ID, ROOT_DOCUMENT_ID);
            row.add(Document.COLUMN_MIME_TYPE, Document.MIME_TYPE_DIR);
            row.add(Document.COLUMN_DISPLAY_NAME, "Rustudio");
            row.add(Document.COLUMN_LAST_MODIFIED, System.currentTimeMillis());
            row.add(Document.COLUMN_FLAGS, 0);
            row.add(Document.COLUMN_SIZE, 0L);
            return result;
        }
        Section top = findSection(documentId);
        File file = resolveFile(documentId);
        if (!file.exists()) {
            throw new FileNotFoundException("Missing document: " + documentId);
        }
        includeFile(result, documentId, file, top != null ? top.label : file.getName(), top != null);
        return result;
    }

    @Override
    public Cursor queryChildDocuments(
        String parentDocumentId,
        String[] projection,
        String sortOrder
    ) throws FileNotFoundException {
        MatrixCursor result = new MatrixCursor(
            projection != null ? projection : DEFAULT_DOCUMENT_PROJECTION
        );
        Context ctx = getContext();
        if (ctx == null) {
            return result;
        }
        if (ROOT_DOCUMENT_ID.equals(parentDocumentId)) {
            for (Section s : SECTIONS) {
                File dir = sectionDir(ctx, s.id);
                if (dir == null) {
                    continue;
                }
                if (!dir.exists()) {
                    dir.mkdirs();
                }
                includeFile(result, s.id, dir, s.label, true);
            }
            Uri notifyUri = DocumentsContract.buildChildDocumentsUri(AUTHORITY, parentDocumentId);
            result.setNotificationUri(ctx.getContentResolver(), notifyUri);
            return result;
        }
        File parent = resolveFile(parentDocumentId);
        if (!parent.isDirectory()) {
            throw new FileNotFoundException("Not a directory: " + parentDocumentId);
        }
        File[] children = parent.listFiles();
        if (children != null) {
            Arrays.sort(children, new Comparator<File>() {
                @Override
                public int compare(File a, File b) {
                    if (a.isDirectory() != b.isDirectory()) {
                        return a.isDirectory() ? -1 : 1;
                    }
                    return a.getName().compareToIgnoreCase(b.getName());
                }
            });
            for (File child : children) {
                String childId = parentDocumentId + "/" + child.getName();
                includeFile(result, childId, child, child.getName(), false);
            }
        }
        Uri notifyUri = DocumentsContract.buildChildDocumentsUri(AUTHORITY, parentDocumentId);
        result.setNotificationUri(ctx.getContentResolver(), notifyUri);
        return result;
    }

    private void includeFile(
        MatrixCursor result,
        String documentId,
        File file,
        String displayName,
        boolean isSectionRoot
    ) {
        int flags = 0;
        if (file.isDirectory()) {
            if (file.canWrite()) {
                flags |= Document.FLAG_DIR_SUPPORTS_CREATE;
            }
        } else if (file.canWrite()) {
            flags |= Document.FLAG_SUPPORTS_WRITE;
        }
        if (!isSectionRoot && file.getParentFile() != null && file.getParentFile().canWrite()) {
            flags |= Document.FLAG_SUPPORTS_DELETE | Document.FLAG_SUPPORTS_RENAME;
        }
        MatrixCursor.RowBuilder row = result.newRow();
        row.add(Document.COLUMN_DOCUMENT_ID, documentId);
        row.add(Document.COLUMN_MIME_TYPE, mimeTypeForFile(file));
        row.add(Document.COLUMN_DISPLAY_NAME, displayName);
        row.add(Document.COLUMN_LAST_MODIFIED, file.lastModified());
        row.add(Document.COLUMN_FLAGS, flags);
        row.add(Document.COLUMN_SIZE, file.isDirectory() ? 0L : file.length());
    }

    @Override
    public ParcelFileDescriptor openDocument(
        String documentId,
        String mode,
        CancellationSignal signal
    ) throws FileNotFoundException {
        File file = resolveFile(documentId);
        if (file.isDirectory()) {
            throw new FileNotFoundException("Cannot open directory as stream: " + documentId);
        }
        int accessMode = ParcelFileDescriptor.parseMode(mode);
        return ParcelFileDescriptor.open(file, accessMode);
    }

    @Override
    public String createDocument(
        String parentDocumentId,
        String mimeType,
        String displayName
    ) throws FileNotFoundException {
        if (ROOT_DOCUMENT_ID.equals(parentDocumentId)) {
            throw new FileNotFoundException("Cannot create items directly in Rustudio root");
        }
        File parent = resolveFile(parentDocumentId);
        if (!parent.isDirectory()) {
            throw new FileNotFoundException("Parent is not a directory: " + parentDocumentId);
        }
        String cleanName = sanitizeName(displayName);
        if (cleanName == null) {
            throw new FileNotFoundException("Invalid display name: " + displayName);
        }
        boolean isDir = Document.MIME_TYPE_DIR.equals(mimeType);
        File target = uniqueChild(parent, cleanName, isDir);
        try {
            if (isDir) {
                if (!target.mkdir()) {
                    throw new FileNotFoundException("Failed to create directory: " + target.getName());
                }
            } else {
                if (!target.createNewFile()) {
                    throw new FileNotFoundException("Failed to create file: " + target.getName());
                }
            }
        } catch (IOException e) {
            throw new FileNotFoundException("Failed to create document: " + e.getMessage());
        }
        notifyChildrenChanged(parentDocumentId);
        return parentDocumentId + "/" + target.getName();
    }

    @Override
    public void deleteDocument(String documentId) throws FileNotFoundException {
        if (ROOT_DOCUMENT_ID.equals(documentId) || findSection(documentId) != null) {
            throw new FileNotFoundException("Cannot delete top-level Rustudio folder: " + documentId);
        }
        File target = resolveFile(documentId);
        if (!target.exists()) {
            throw new FileNotFoundException("Document does not exist: " + documentId);
        }
        if (!deleteRecursive(target)) {
            throw new FileNotFoundException("Failed to delete: " + documentId);
        }
        notifyChildrenChanged(parentDocIdOf(documentId));
    }

    @Override
    public void removeDocument(String documentId, String parentDocumentId) throws FileNotFoundException {
        deleteDocument(documentId);
    }

    @Override
    public String renameDocument(String documentId, String displayName) throws FileNotFoundException {
        if (ROOT_DOCUMENT_ID.equals(documentId) || findSection(documentId) != null) {
            throw new FileNotFoundException("Cannot rename top-level Rustudio folder: " + documentId);
        }
        String cleanName = sanitizeName(displayName);
        if (cleanName == null) {
            throw new FileNotFoundException("Invalid rename target: " + displayName);
        }
        File src = resolveFile(documentId);
        if (!src.exists()) {
            throw new FileNotFoundException("Document does not exist: " + documentId);
        }
        File parent = src.getParentFile();
        if (parent == null) {
            throw new FileNotFoundException("No parent directory for: " + documentId);
        }
        File dst = new File(parent, cleanName);
        if (dst.equals(src)) {
            return documentId;
        }
        if (dst.exists()) {
            dst = uniqueChild(parent, cleanName, src.isDirectory());
        }
        if (!src.renameTo(dst)) {
            throw new FileNotFoundException("Failed to rename: " + documentId);
        }
        String parentDocId = parentDocIdOf(documentId);
        notifyChildrenChanged(parentDocId);
        return parentDocId + "/" + dst.getName();
    }

    @Override
    public boolean isChildDocument(String parentDocumentId, String documentId) {
        if (parentDocumentId == null || documentId == null) {
            return false;
        }
        if (ROOT_DOCUMENT_ID.equals(parentDocumentId)) {
            return !ROOT_DOCUMENT_ID.equals(documentId);
        }
        return documentId.startsWith(parentDocumentId + "/");
    }

    @Override
    public String getDocumentType(String documentId) throws FileNotFoundException {
        if (ROOT_DOCUMENT_ID.equals(documentId)) {
            return Document.MIME_TYPE_DIR;
        }
        return mimeTypeForFile(resolveFile(documentId));
    }

    private static String sanitizeName(String name) {
        if (name == null) {
            return null;
        }
        String trimmed = name.trim();
        if (trimmed.isEmpty() || ".".equals(trimmed) || "..".equals(trimmed)) {
            return null;
        }
        if (trimmed.indexOf('/') >= 0 || trimmed.indexOf('\\') >= 0 || trimmed.indexOf('\0') >= 0) {
            return null;
        }
        return trimmed;
    }

    private static File uniqueChild(File parent, String name, boolean isDir) {
        File candidate = new File(parent, name);
        if (!candidate.exists()) {
            return candidate;
        }
        String stem = name;
        String ext = "";
        if (!isDir) {
            int dot = name.lastIndexOf('.');
            if (dot > 0) {
                stem = name.substring(0, dot);
                ext = name.substring(dot);
            }
        }
        for (int i = 1; i < 10_000; i++) {
            candidate = new File(parent, stem + " (" + i + ")" + ext);
            if (!candidate.exists()) {
                return candidate;
            }
        }
        return new File(parent, stem + "_" + System.currentTimeMillis() + ext);
    }

    private static boolean deleteRecursive(File target) {
        if (target.isDirectory()) {
            File[] children = target.listFiles();
            if (children != null) {
                for (File child : children) {
                    if (!deleteRecursive(child)) {
                        return false;
                    }
                }
            }
        }
        return target.delete();
    }

    private static String mimeTypeForFile(File file) {
        if (file.isDirectory()) {
            return Document.MIME_TYPE_DIR;
        }
        String name = file.getName();
        int dot = name.lastIndexOf('.');
        if (dot >= 0 && dot + 1 < name.length()) {
            String ext = name.substring(dot + 1).toLowerCase(Locale.US);
            switch (ext) {
                case "luau":
                case "lua":
                case "toml":
                case "log":
                case "txt":
                    return "text/plain";
                case "json":
                    return "application/json";
                case "rbxlx":
                case "rbxmx":
                    return "application/xml";
                case "rsaddon":
                case "zip":
                    return "application/zip";
                case "png":
                    return "image/png";
                case "jpg":
                case "jpeg":
                    return "image/jpeg";
                case "rbxl":
                case "rbxm":
                    return "application/octet-stream";
                default: {
                    String mapped = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
                    if (mapped != null) {
                        return mapped;
                    }
                }
            }
        }
        return "application/octet-stream";
    }
}
