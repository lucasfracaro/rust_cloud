// Talking to a rust_cloud folder: which paths belong to one, and their state.
#pragma once

#include <QString>
#include <optional>

namespace cloudfs
{
// True if the path is inside a mounted rust_cloud folder.
bool isCloudPath(const QString &path);
// The item's state ("online", "cached", "kept", "pending", "error"…), read
// from the user.cloud.state attribute. Can wait on the service: call it off
// the main thread.
std::optional<QString> state(const QString &path);
// Asks for "keep on this device" (true) or "free up space" (false).
// Returns an error message, empty when it worked.
QString setKeep(const QString &path, bool keep);
// Portuguese when the system speaks it.
QString tr(const char *en, const char *pt);
}
