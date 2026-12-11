# rust_cloud — contexto para o Claude

- Dono: Lucas (Brasil). Responda em português do Brasil; código, comentários, commits e README
  em inglês (README.pt-BR.md é a tradução: mudou um, mude o outro).
- Objetivo: Google Drive para computador no Linux/KDE (CachyOS, Plasma 6, Dolphin), com várias
  nuvens e contas ao mesmo tempo, cada uma numa pasta (`~/Nuvens/<nome>`). Sem explorador
  próprio: pasta FUSE + plugins do Dolphin + bandeja.
- Plano completo (etapas E0–E5): https://claude.ai/artifact/FaGLSC74eaJaDa9LuCGvyY
- Apagar na pasta = lixeira da nuvem; "Liberar espaço" = só a cópia local.
- Listagens sempre do SQLite local (nunca esperar a rede no FUSE).
- Outras nuvens (MEGA, OneDrive, Dropbox) pelo `rclone rcd` (E5); Google Drive nativo.
- Testes no notebook do Lucas. Antes de commitar: `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`. Commit e push direto na `main`.
- `RUST_CLOUD_HOME=/pasta` isola config, dados e a pasta das nuvens (testes).
