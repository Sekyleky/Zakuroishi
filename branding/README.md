# Zakuroishi branding

`zakuroishi.svg` is the user-supplied logo, redrawn as 16 clean facets in the
interface's garnet colours on a graphite tile (`docs/zakuroishi.svg` is a copy).
`brand_logo.xml` and `brand_foreground.xml` are the same facets as Android vectors.

The launcher uses an adaptive icon with the stone inset by one sixth on each edge
over the matching `icon_background`, so round and rounded masks keep it whole. Both
Windows and container APK builds compile these standard Android resources.

The visible app name is Zakuroishi. Package `io.github.zakuro.android`, JNI names,
deep links, frontend reference identifiers, backup formats and existing export
folder names stay stable so upgrades retain installed games and saves. Credits
to the upstream Zakuro project retain its original name.
