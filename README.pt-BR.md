# rust_cloud

Suas nuvens como pastas no desktop Linux, do jeito do Google Drive para computador no Windows:
todos os arquivos aparecem numa pasta comum, só são baixados quando abertos e podem ficar
offline ou liberar espaço com o botão direito no Dolphin. Várias nuvens e contas ao mesmo
tempo, cada uma na sua pasta (`~/Nuvens/Google Drive`, `~/Nuvens/MEGA`…). Feito para o KDE
Plasma.

[English](README.md)

## Estado

Começo. As etapas **E0** e **E1** estão prontas: login pelo navegador, cópia local da árvore
do Drive (SQLite) atualizada pelas mudanças do Drive, e uma pasta só leitura por conta (FUSE)
cujos arquivos são baixados em trechos de 4 MB conforme os programas leem. A escrita vem na E2.

| Etapa | O quê | Estado |
| --- | --- | --- |
| E0 | Login, várias contas, listagem e mudanças, CLI | pronta |
| E1 | Pasta FUSE só leitura, download ao abrir, cache, Locais do Dolphin | pronta |
| E2 | Escrita: criar, editar, renomear, mover, apagar (lixeira da nuvem), fila de envio | |
| E3 | Estados dos arquivos, "Manter neste dispositivo" / "Liberar espaço" no Dolphin, bandeja | |
| E4 | Ícones de estado no Dolphin, janela de configurações, Google Docs como atalhos | |
| E5 | Outras nuvens pelo rclone (MEGA, OneDrive, Dropbox…), pastas espelhadas, AUR | |

## Como funciona

- Um serviço do usuário em Rust guarda a árvore de cada conta num SQLite. As listagens saem
  dele, então o gerenciador de arquivos nunca espera a rede; só o conteúdo é baixado, quando
  pedido.
- Cada conta é montada por FUSE, então a pasta funciona em qualquer programa, não só no Dolphin.
- Apagar na pasta manda o arquivo para a lixeira da nuvem. "Liberar espaço" apaga só a cópia
  local.
- Os provedores implementam o trait `Backend` (`src/backend`). O Google Drive é nativo; as
  outras nuvens vão pelo `rclone rcd`, sem o usuário precisar configurar o rclone.

## Testar

```sh
cargo build --release
./target/release/rust_cloud account add gdrive   # abre o navegador para entrar
./target/release/rust_cloud ls "Google Drive" -l
./target/release/rust_cloud status
./target/release/rust_cloud daemon               # monta ~/Nuvens/<nome> e mantém sincronizado
./target/release/rust_cloud service install      # ou roda em segundo plano no login
```

Sem conta de nuvem, uma pasta local pode fazer o papel da nuvem:
`rust_cloud account add localdir --path ~/alguma/pasta --name Teste`.

`getfattr -n user.cloud.state ARQUIVO` diz se o arquivo está `online`, `partial` (parte
baixada), `cached` (baixado) ou é um `document` (Google Docs aparecem como atalhos `.desktop` que
abrem no navegador).

O token do login fica no chaveiro do desktop (KWallet ou GNOME Keyring, pelo `secret-tool`).

### Cliente OAuth do Google

O Google exige que todo app seja registrado (um "client ID"); cada usuário depois entra com a
própria conta. Enquanto o rust_cloud não traz o seu, crie um:

1. No [Google Cloud Console](https://console.cloud.google.com/), crie um projeto e ative a
   **Google Drive API**.
2. *Google Auth Platform → Branding*: nome do app e seu e-mail. *Público-alvo*: Externo, depois
   **Publicar app** (em "Teste", o login vence em 7 dias).
3. *Clientes → Criar cliente*: tipo **App para computador**. Baixe o JSON.
4. Salve como `~/.config/rust_cloud/client.json`.

Apps não verificados mostram o aviso "O Google não verificou este app" (Avançado → continuar)
e aceitam até 100 usuários.

## Licença

MIT
