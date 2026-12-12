// State icons on the files of a rust_cloud folder, like the Drive app on
// Windows: cloud = only online, green check = on this computer, filled green
// check = always kept here, arrows = being sent or fetched, red X = could not
// be sent.

#include "cloudfs.h"

#include <KOverlayIconPlugin>

#include <QDBusConnection>
#include <QFutureWatcher>
#include <QHash>
#include <QSet>
#include <QUrl>
#include <QtConcurrentRun>

static QStringList overlaysFor(const std::optional<QString> &state)
{
    if (!state) {
        return {};
    }
    const QString &s = *state;
    QString icon;
    if (s == QLatin1String("online") || s == QLatin1String("partial") || s == QLatin1String("document")) {
        icon = QStringLiteral("rust-cloud-online");
    } else if (s == QLatin1String("cached")) {
        icon = QStringLiteral("rust-cloud-synced");
    } else if (s == QLatin1String("kept") || s == QLatin1String("folder-kept")) {
        icon = QStringLiteral("rust-cloud-kept");
    } else if (s == QLatin1String("pending") || s == QLatin1String("downloading")) {
        icon = QStringLiteral("rust-cloud-syncing");
    } else if (s == QLatin1String("error")) {
        icon = QStringLiteral("rust-cloud-error");
    } else {
        return {};
    }
    return {icon};
}

// Dolphin loads overlay plugins with QPluginLoader and casts the instance
// itself, so this is a plain Qt plugin, not a KPluginFactory.
class RustCloudOverlay : public KOverlayIconPlugin
{
    Q_OBJECT
    Q_PLUGIN_METADATA(IID "org.rust_cloud.overlayiconplugin" FILE "overlay.json")
public:
    RustCloudOverlay()
        : KOverlayIconPlugin(nullptr)
    {
        // The service announces state changes as KDirNotify FilesChanged.
        QDBusConnection::sessionBus().connect(QString(),
                                              QString(),
                                              QStringLiteral("org.kde.KDirNotify"),
                                              QStringLiteral("FilesChanged"),
                                              this,
                                              SLOT(onFilesChanged(QStringList)));
    }

    QStringList getOverlays(const QUrl &url) override
    {
        if (!url.isLocalFile()) {
            return {};
        }
        const QString path = url.toLocalFile();
        if (!cloudfs::isCloudPath(path)) {
            return {};
        }
        refresh(path);
        return m_known.value(path);
    }

private Q_SLOTS:
    void onFilesChanged(const QStringList &urls)
    {
        for (const QString &u : urls) {
            const QUrl url(u);
            if (url.isLocalFile() && cloudfs::isCloudPath(url.toLocalFile())) {
                refresh(url.toLocalFile());
            }
        }
    }

private:
    // Reads the state off the main thread (the folder may be waiting on the
    // network) and tells Dolphin when it differs from what it showed.
    void refresh(const QString &path)
    {
        if (m_running.contains(path)) {
            return;
        }
        m_running.insert(path);
        auto *watcher = new QFutureWatcher<QStringList>(this);
        connect(watcher, &QFutureWatcher<QStringList>::finished, this, [this, watcher, path] {
            const QStringList overlays = watcher->result();
            watcher->deleteLater();
            m_running.remove(path);
            const auto known = m_known.constFind(path);
            if (known != m_known.constEnd() && *known == overlays) {
                return;
            }
            m_known.insert(path, overlays);
            Q_EMIT overlaysChanged(QUrl::fromLocalFile(path), overlays);
        });
        watcher->setFuture(QtConcurrent::run([path] {
            return overlaysFor(cloudfs::state(path));
        }));
    }

    QHash<QString, QStringList> m_known;
    QSet<QString> m_running;
};

#include "overlay.moc"
