# rust_cloud — contexto para o Claude

- Dono: Lucas (Brasil). Responda em português do Brasil; código, comentários, commits e README
  em inglês (README.pt-BR.md é a tradução: mudou um, mude o outro).
- Objetivo: Google Drive para computador no Linux/KDE (CachyOS, Plasma 6, Dolphin), com várias
  nuvens e contas ao mesmo tempo, cada uma numa pasta (`~/Nuvens/<nome>`). Sem explorador
  próprio: pasta FUSE + plugins do Dolphin + bandeja.
- Plano completo (etapas E0–E5): https://claude.ai/artifact/FaGLSC74eaJaDa9LuCGvyY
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
- E5 = backup de pastas do PC (aprovado pelo Lucas 2026-12-12); E6 = rclone.
- Listagens sempre do SQLite local (nunca esperar a rede no FUSE).
- Outras nuvens (MEGA, OneDrive, Dropbox) pelo `rclone rcd` (E5); Google Drive nativo.
- Testes no notebook do Lucas (serviço em `~/.local/bin/rust_cloud`; rodar `./install.sh`
  depois de mudar o código). Testes de escrita no Drive real só numa pasta de teste. Antes de commitar: `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`. Commit e push direto na `main`.
- `RUST_CLOUD_HOME=/pasta` isola config, dados e a pasta das nuvens (testes).
