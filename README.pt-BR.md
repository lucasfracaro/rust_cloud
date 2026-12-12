# rust_cloud

Suas nuvens como pastas no desktop Linux, do jeito do Google Drive para computador no Windows:
todos os arquivos aparecem numa pasta comum, só são baixados quando abertos e podem ficar
offline ou liberar espaço com o botão direito no Dolphin. Várias nuvens e contas ao mesmo
tempo, cada uma na sua pasta (`~/Nuvens/Google Drive`, `~/Nuvens/MEGA`…). Feito para o KDE
Plasma.

[English](README.md)

## Estado

Começo. As etapas **E0** a **E4** estão prontas: uma janela de configuração que faz o login
pelo navegador, cópia local da árvore do Drive (SQLite) atualizada pelas mudanças do Drive, e uma
pasta por conta (FUSE) cujos arquivos são baixados em trechos de 4 MB conforme os programas leem.
Dá para criar, editar, mover e apagar arquivos nela; as mudanças sobem por uma fila que aguenta
ficar sem internet e guarda as duas versões quando o arquivo também mudou na nuvem. O Dolphin
mostra o estado de cada arquivo (nuvem = só online, check verde = neste computador, check cheio =
sempre mantido aqui, setas = sincronizando, X vermelho = não foi enviado) e tem **Manter neste
dispositivo** / **Liberar espaço** no botão direito. Um ícone na bandeja mostra o estado,
pausa a sincronização e abre as pastas.

| Etapa | O quê | Estado |
| --- | --- | --- |
| E0 | Login, várias contas, listagem e mudanças, CLI | pronta |
| E1 | Pasta FUSE só leitura, download ao abrir, cache, Locais do Dolphin | pronta |
| E2 | Escrita, fila de envio, cópias de conflito, janela de configuração, modos de download e de exclusão | pronta |
| E3 | Estados dos arquivos, "Manter neste dispositivo" / "Liberar espaço" no Dolphin, bandeja, notificações | pronta |
| E4 | Ícones de estado no Dolphin, janela de configurações, Google Docs como atalhos | pronta |
| E5 | Backup de pastas do PC (Documentos, Área de trabalho, Imagens…), por pasta: sincronizar ou apagar só aqui | pronta |
| E6 | Outras nuvens pelo rclone (MEGA, OneDrive, Dropbox…), AUR | |

## Como funciona

- Um serviço do usuário em Rust guarda a árvore de cada conta num SQLite. As listagens saem
  dele, então o gerenciador de arquivos nunca espera a rede; só o conteúdo é baixado, quando
  pedido.
- Cada conta é montada por FUSE, então a pasta funciona em qualquer programa, não só no Dolphin.
- Cada conta escolhe, na janela de configuração:
  - **Downloads**: sob demanda (o arquivo é baixado ao abrir) ou tudo guardado neste computador.
  - **Ao apagar**: na nuvem também (vai para a lixeira da nuvem), ou só aqui: a cópia local sai e
    o arquivo continua na pasta como "só online", porque a pasta mostra o que está na nuvem. Um
    arquivo que nunca foi baixado só existe na nuvem, então no primeiro modo apagar apaga lá.
- O "Mover para a lixeira" do Dolphin segue a mesma escolha; a lixeira dentro da pasta da nuvem
  fica só neste computador.
- Arquivos temporários e de trava (`.~lock.*#`, `~$*`, `*.swp`, `*.part`…) ficam só neste
  computador.
- **Backup de pastas do PC** (Documentos, Área de trabalho, Imagens…), como o Drive do Windows:
  cada pasta vai para `Computadores/<este PC>/<pasta>` numa nuvem e escolhe o modo:
  - **Sincronizar**: os dois lados ficam iguais; apagar num lado apaga no outro (os arquivos
    deste computador vão para a lixeira do KDE, os da nuvem para a lixeira da nuvem).
  - **Apagar só no PC**: a nuvem guarda uma cópia do que for apagado aqui. Apagar esse arquivo
    na pasta da nuvem, onde está a única cópia, pede confirmação duas vezes.

  As mudanças daqui chegam pelo inotify e as da nuvem pelo feed de mudanças: sem varredura
  constante. Arquivo mudado dos dois lados guarda as duas versões. Se a maior parte dos arquivos
  de uma pasta some da nuvem de uma vez, nada é apagado aqui e um aviso explica. A mesma pasta em
  mais de uma nuvem é possível, mas vem desligada (gasta pouco processamento, mas mais internet e
  espaço na nuvem).
- Os provedores implementam o trait `Backend` (`src/backend`). O Google Drive é nativo; as
  outras nuvens vão pelo `rclone rcd`, sem o usuário precisar configurar o rclone.

## Instalar

```sh
./install.sh
```

Compila o programa (precisa de `rust` e `fuse3`; os plugins do Dolphin precisam do `cmake`),
instala em `~/.local/bin` com o atalho **rust_cloud** no menu de aplicativos e os plugins do
Dolphin em `~/.local` (aparecem depois de sair e entrar na sessão uma vez), e abre a janela de
configuração. Nela você conecta a
conta, escolhe a pasta (digitando o caminho ou em **Procurar…**), os modos de download e de
exclusão, e o serviço fica configurado para iniciar com a sessão. Nada mais para rodar. No Arch,
`packaging/arch/PKGBUILD` gera um pacote.

O mesmo pelo terminal:

```sh
rust_cloud account add gdrive --folder ~/Drive --download on-demand --delete cloud
rust_cloud account set "Google Drive" --delete here
rust_cloud status
rust_cloud ls "Google Drive" -l
rust_cloud keep ~/Nuvens/Google\ Drive/Fotos   # manter neste dispositivo
rust_cloud free ~/Nuvens/Google\ Drive/Fotos   # liberar espaço
rust_cloud backup add ~/Documentos --mode sync   # backup de uma pasta do PC (--mode here: apagar só no PC)
rust_cloud backup list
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
