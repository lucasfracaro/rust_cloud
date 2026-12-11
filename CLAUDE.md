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
- Pedido para a E4: ícones no Dolphin no estilo do Windows (nuvem = só online, check verde =
  sincronizado, X vermelho = conflito). Conflito sai da fila de envio e das mudanças do Drive,
  sem varredura.
- Listagens sempre do SQLite local (nunca esperar a rede no FUSE).
- Outras nuvens (MEGA, OneDrive, Dropbox) pelo `rclone rcd` (E5); Google Drive nativo.
- Testes no notebook do Lucas (serviço em `~/.local/bin/rust_cloud`; rodar `./install.sh`
  depois de mudar o código). Testes de escrita no Drive real só numa pasta de teste. Antes de commitar: `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`. Commit e push direto na `main`.
- `RUST_CLOUD_HOME=/pasta` isola config, dados e a pasta das nuvens (testes).
