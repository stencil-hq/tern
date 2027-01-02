package so.stencil.platform;

import android.content.ClipDescription;
import android.webkit.MimeTypeMap;
import java.util.ArrayList;
import java.util.Locale;

/** Media declarations for native pickers and shares, including providers started before JNI. */
final class FileMedia {
    private FileMedia() {}

    /** Canonical media type for a suffix, or Android's installed mapping for an unknown format. */
    private static String forExtension(String extension) {
        String key = extension.toLowerCase(Locale.ROOT);
        String type = FileMediaCatalog.forExtension(key);
        return type != null ? type : MimeTypeMap.getSingleton().getMimeTypeFromExtension(key);
    }

    /** Distinct picker types; null means that restricting the picker would hide possible matches. */
    static String[] filter(String[] extensions) {
        if (extensions.length == 0) return null;
        ArrayList<String> types = new ArrayList<>();
        for (String extension : extensions) {
            String type = forExtension(extension);
            if (type == null) return null;
            if (!types.contains(type)) types.add(type);
        }
        return types.toArray(new String[0]);
    }

    /** Type sent with a shared file; longest registered compound suffix wins. */
    static String forPath(String path) {
        int leaf = path.lastIndexOf('/') + 1;
        int last = path.lastIndexOf('.');
        if (last <= leaf || last == path.length() - 1) return FileMediaCatalog.BINARY;
        for (int dot = path.indexOf('.', leaf + 1); dot >= 0; dot = path.indexOf('.', dot + 1)) {
            String key = path.substring(dot + 1).toLowerCase(Locale.ROOT);
            String type = FileMediaCatalog.forExtension(key);
            if (type != null) return type;
        }
        String type = forExtension(path.substring(last + 1));
        return type != null ? type : FileMediaCatalog.BINARY;
    }

    /** Suffix preferred for a received representation when its display name omits one. */
    static String extension(String type) {
        if (type == null) return null;
        int semi = type.indexOf(';');
        String key = (semi >= 0 ? type.substring(0, semi) : type).trim().toLowerCase(Locale.ROOT);
        String ext = FileMediaCatalog.forType(key);
        return ext != null ? ext : MimeTypeMap.getSingleton().getExtensionFromMimeType(key);
    }

    /** Whether an incoming Android declaration offers an image. */
    static boolean image(String type) {
        return ClipDescription.compareMimeTypes(type, FileMediaCatalog.IMAGE);
    }

    /** Whether an incoming Android declaration offers a video. */
    static boolean video(String type) {
        return ClipDescription.compareMimeTypes(type, FileMediaCatalog.VIDEO);
    }

    /** Use a provider's declaration first; a wildcard intent is not a file type. */
    static String offered(String provider, String intent) {
        return provider != null || intent == null || intent.endsWith("/*") ? provider : intent;
    }
}
