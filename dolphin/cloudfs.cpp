#include "cloudfs.h"

#include <QDateTime>
#include <QFile>
#include <QLocale>
#include <QMutex>
#include <QStringList>

#include <cerrno>
#include <cstring>
#include <sys/xattr.h>

namespace cloudfs
{

static QStringList mountPoints()
{
    // Re-read /proc/self/mounts at most every few seconds.
    static QMutex lock;
    static QStringList cached;
    static qint64 readAt = 0;
    QMutexLocker guard(&lock);
    const qint64 now = QDateTime::currentMSecsSinceEpoch();
    if (now - readAt < 3000) {
        return cached;
    }
    readAt = now;
    cached.clear();
    QFile f(QStringLiteral("/proc/self/mounts"));
    if (!f.open(QIODevice::ReadOnly)) {
        return cached;
    }
    for (const QByteArray &line : f.readAll().split('\n')) {
        const QList<QByteArray> parts = line.split(' ');
        if (parts.size() > 2 && parts[2] == "fuse.rust_cloud") {
            // /proc escapes spaces as \040
            QString point = QString::fromUtf8(parts[1]).replace(QStringLiteral("\\040"), QStringLiteral(" "));
            cached << point;
        }
    }
    return cached;
}

bool isCloudPath(const QString &path)
{
    for (const QString &point : mountPoints()) {
        if (path == point || path.startsWith(point + QLatin1Char('/'))) {
            return true;
        }
    }
    return false;
}

std::optional<QString> state(const QString &path)
{
    char buf[64];
    const QByteArray p = QFile::encodeName(path);
    const ssize_t n = getxattr(p.constData(), "user.cloud.state", buf, sizeof buf);
    if (n <= 0) {
        return std::nullopt;
    }
    return QString::fromUtf8(buf, n);
}

QString setKeep(const QString &path, bool keep)
{
    const QByteArray p = QFile::encodeName(path);
    const char *value = keep ? "1" : "0";
    if (setxattr(p.constData(), "user.cloud.keep", value, 1, 0) == 0) {
        return {};
    }
    return QStringLiteral("%1: %2").arg(path, QString::fromLocal8Bit(std::strerror(errno)));
}

QString tr(const char *en, const char *pt)
{
    static const bool portuguese = QLocale::system().name().startsWith(QLatin1String("pt"));
    return QString::fromUtf8(portuguese ? pt : en);
}

}
