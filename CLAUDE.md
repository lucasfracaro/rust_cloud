# rust_cloud — contexto para o Claude

- Dono: Lucas (Brasil). Responda em português do Brasil; código, comentários, commits e README
  em inglês (README.pt-BR.md é a tradução: mudou um, mude o outro).
- Objetivo: Google Drive para computador no Linux/KDE (CachyOS, Plasma 6, Dolphin), com várias
  nuvens e contas ao mesmo tempo, cada uma numa pasta (`~/Nuvens/<nome>`). Sem explorador
  próprio: pasta FUSE + plugins do Dolphin + bandeja.
- Plano completo (etapas E0–E6): https://claude.ai/artifact/FaGLSC74eaJaDa9LuCGvyY
- Modos por conta (janela `rust_cloud setup`, `account set`): download `on-demand`/`all` e
  apagar `cloud` (lixeira da nuvem) / `here` (decisão do Lucas, 2026-12-11: só libera o espaço,
  o arquivo continua visível como "só online"; nada fica oculto). "Liberar espaço" = sempre só a
  cópia local. Arquivo não baixado no modo `cloud`: apagar apaga na nuvem.
- Lixeira do Dolphin: `.Trash-UID` na raiz é só local; mover um item da nuvem para
  `.Trash-UID/files` = apagar pelo modo da conta (e o `.trashinfo` some). Item da nuvem não pode
  ir para pasta só local (EXDEV).
- Instalação sem terminal (pedido do Lucas): `install.sh` (usuário, ~/.local/bin + atalho no
  menu) ou `packaging/arch/PKGBUILD`; a janela instala/reinicia o serviço (`setup::apply_service`).
- E3/E4 (2026-12-12): `user.cloud.keep` ("1" manter, "0" liberar) por setxattr na pasta (CLI
  `keep`/`free`, menu do Dolphin); escolhas na tabela `keep` (a mais próxima subindo a árvore
  vale; `wanted_files`). Estados no `user.cloud.state`: online/partial/cached/kept/downloading/
  pending/error/document/local/folder/folder-kept. O serviço avisa o Dolphin por D-Bus
  (`org.kde.KDirNotify.FilesChanged`), sem varredura. Bandeja (ksni) no próprio serviço, pausa
  em `daemon::PAUSED`; avisos por notify-send (conflito, envio falhando 3×).
- Plugins do Dolphin em `dolphin/` (C++/Qt, sem ECM): o de ícones é plugin Qt puro
  (`Q_PLUGIN_METADATA`; o Dolphin faz `qobject_cast` da instância), o do menu é
  `K_PLUGIN_CLASS_WITH_JSON`. Instalação de usuário em ~/.local + `QT_PLUGIN_PATH` em
  ~/.config/plasma-workspace/env/rust_cloud.sh (vale depois de sair e entrar). Teste visual:
  Dolphin num Xvfb dentro de `dbus-run-session` com o serviço de teste.
- E5 pronto (2026-12-12): backup de pastas do PC, `src/backup.rs`. Config em
  ~/.config/rust_cloud/backups.toml (`[[backup]] path/account/mode/remote`, `redundancy`).
  Uma thread por backup no serviço (`daemon::mount`), com inotify (2 s), geração da conta e a
  cada 15 min. Registro por arquivo na tabela `backup_files` do banco da conta (tamanho+mtime
  aqui, versão lá) decide quem mudou. Modo `here`: apagado aqui vira `gone=1` e fica na nuvem;
  apagar na pasta da nuvem algo `gone` pede duas confirmações (kdialog) e um "sim" vale 2 min
  para a mesma pasta. Proteções: começo novo (`remote` vazio) limpa os registros e nunca apaga
  aqui; >20 e >50% sumindo da nuvem não apaga nada aqui. Arquivos do backup ficam fora do
  `mirror_pass` (não duplica no cache). Renomear aqui = apagar + criar. `RUST_CLOUD_HOME`
  nunca mexe no serviço real (`setup::apply_service`). /tmp é tmpfs: sem lixeira, o teste de
  "apagado na nuvem" só move para a lixeira em pastas do home.
- E6 = rclone.
- Listagens sempre do SQLite local (nunca esperar a rede no FUSE).
- Outras nuvens (MEGA, OneDrive, Dropbox) pelo `rclone rcd` (E6); Google Drive nativo.
- Testes no notebook do Lucas (serviço em `~/.local/bin/rust_cloud`; rodar `./install.sh`
  depois de mudar o código). Testes de escrita no Drive real só numa pasta de teste. Antes de commitar: `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`. Commit e push direto na `main`.
- `RUST_CLOUD_HOME=/pasta` isola config, dados e a pasta das nuvens (testes).
