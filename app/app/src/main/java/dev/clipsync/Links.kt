package dev.clipsync

/** Public links shown in the app. */
object Links {
    const val WEBSITE = "https://clipsync.thecodingant.in"
    const val PRIVACY = "https://clipsync.thecodingant.in/privacy"
    const val SUPPORT = "https://ko-fi.com/nitesh000"

    /**
     * Shows the Ko-fi "Support ClipSync" link. Set to false for the Play Store build if Google's
     * payments policy review objects to external donation links.
     */
    val SHOW_SUPPORT: Boolean = BuildConfig.SHOW_SUPPORT_LINK
}
