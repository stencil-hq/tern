// The native side of StencilActivity for ImeReplayTest: nativeEdit hands each
// edit to the test's simulated native field (ImeReplayTest.edit) instead of
// the app's queue, nativePictureRead each picture read to
// ImeReplayTest.pictureRead, and nativePictureRoom asks ImeReplayTest.room.
#include <jni.h>
#include <string.h>

JNIEXPORT void JNICALL Java_so_stencil_platform_StencilActivity_nativeEdit(
		JNIEnv *env, jclass activity, jlong generation, jlong seq, jint kind, jstring text,
		jint start, jint end) {
	(void)activity;
	jclass test = (*env)->FindClass(env, "so/stencil/platform/ImeReplayTest");
	if (test == NULL) {
		return;
	}
	jmethodID edit =
			(*env)->GetStaticMethodID(env, test, "edit", "(JJILjava/lang/String;II)V");
	if (edit != NULL) {
		(*env)->CallStaticVoidMethod(env, test, edit, generation, seq, kind, text, start, end);
	}
	(*env)->DeleteLocalRef(env, test);
}

JNIEXPORT void JNICALL Java_so_stencil_platform_StencilActivity_nativePictureRead(
		JNIEnv *env, jclass activity, jint id, jbyteArray bytes) {
	(void)activity;
	jclass test = (*env)->FindClass(env, "so/stencil/platform/ImeReplayTest");
	if (test == NULL) {
		return;
	}
	jmethodID read = (*env)->GetStaticMethodID(env, test, "pictureRead", "(I[B)V");
	if (read != NULL) {
		(*env)->CallStaticVoidMethod(env, test, read, id, bytes);
	}
	(*env)->DeleteLocalRef(env, test);
}

JNIEXPORT jboolean JNICALL Java_so_stencil_platform_StencilActivity_nativePictureRoom(
		JNIEnv *env, jclass activity) {
	(void)activity;
	jclass test = (*env)->FindClass(env, "so/stencil/platform/ImeReplayTest");
	if (test == NULL) {
		return JNI_FALSE;
	}
	jfieldID room = (*env)->GetStaticFieldID(env, test, "room", "Z");
	jboolean has = room != NULL ? (*env)->GetStaticBooleanField(env, test, room) : JNI_FALSE;
	(*env)->DeleteLocalRef(env, test);
	return has;
}

// Only the PNGs the test inserts are of a type programs read.
JNIEXPORT jstring JNICALL Java_so_stencil_platform_StencilActivity_nativePictureType(
		JNIEnv *env, jclass activity, jbyteArray bytes) {
	(void)activity;
	static const jbyte png[8] = {(jbyte)0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n'};
	jbyte head[8];
	if ((*env)->GetArrayLength(env, bytes) < 8) {
		return NULL;
	}
	(*env)->GetByteArrayRegion(env, bytes, 0, 8, head);
	return memcmp(head, png, sizeof png) == 0 ? (*env)->NewStringUTF(env, "image/png") : NULL;
}
