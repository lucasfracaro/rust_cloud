// "Keep on this device" and "Free up space" in Dolphin's context menu, only
// for items of a rust_cloud folder.

#include "cloudfs.h"

#include <KAbstractFileItemActionPlugin>
#include <KFileItem>
#include <KFileItemListProperties>
#include <KPluginFactory>

#include <QAction>
#include <QWidget>
#include <QIcon>
#include <QPointer>
#include <QtConcurrentRun>

class RustCloudActions : public KAbstractFileItemActionPlugin
{
    Q_OBJECT
public:
    RustCloudActions(QObject *parent, const QVariantList &)
        : KAbstractFileItemActionPlugin(parent)
    {
    }

    QList<QAction *> actions(const KFileItemListProperties &props, QWidget *parent) override
    {
        QStringList paths;
        for (const KFileItem &item : props.items()) {
            const QString path = item.localPath();
            if (path.isEmpty() || !cloudfs::isCloudPath(path)) {
                return {};
            }
            paths << path;
        }
        if (paths.isEmpty()) {
            return {};
        }
        auto *keep = new QAction(QIcon::fromTheme(QStringLiteral("rust-cloud-kept"), QIcon::fromTheme(QStringLiteral("emblem-checked"))),
                                 cloudfs::tr("Keep on this device", "Manter neste dispositivo"),
                                 parent);
        auto *free = new QAction(QIcon::fromTheme(QStringLiteral("rust-cloud-online"), QIcon::fromTheme(QStringLiteral("cloud-upload"))),
                                 cloudfs::tr("Free up space", "Liberar espaço"),
                                 parent);
        connect(keep, &QAction::triggered, this, [this, paths] {
            run(paths, true);
        });
        connect(free, &QAction::triggered, this, [this, paths] {
            run(paths, false);
        });
        return {keep, free};
    }

private:
    // Freeing may first send changes not uploaded yet: never on the main thread.
    void run(const QStringList &paths, bool keep)
    {
        QPointer<RustCloudActions> self(this);
        (void)QtConcurrent::run([self, paths, keep] {
            QStringList errors;
            for (const QString &p : paths) {
                const QString e = cloudfs::setKeep(p, keep);
                if (!e.isEmpty()) {
                    errors << e;
                }
            }
            if (!errors.isEmpty() && self) {
                QMetaObject::invokeMethod(self, [self, errors] {
                    if (self) {
                        Q_EMIT self->error(errors.join(QLatin1Char('\n')));
                    }
                });
            }
        });
    }
};

K_PLUGIN_CLASS_WITH_JSON(RustCloudActions, "actions.json")

#include "actions.moc"
