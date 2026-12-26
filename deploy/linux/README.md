# Linux 独立服务端

适用于 Linux x86-64。下载 `WeComArchive-linux-x86_64.tar.gz`。如需生成或升级采集端，请同时下载同版本的 `WeComArchive.exe`。解压 Linux 包后进入 `WeComArchive-linux-x86_64/`，执行 `sha256sum -c SHA256SUMS`。浏览器可管理归档、采集计划、附件和导出。采集仍在获得授权的 Windows 设备上运行。

## 首次启动

在新解压的目录中，以能运行 Docker Compose 的普通用户执行。仅首次创建凭据。主密钥为 32 个随机原始字节，初始访问令牌至少 24 个可见 ASCII 字符。以下命令如遇已有目录或文件会停止，避免覆盖凭据。

```sh
(
  set -euC
  umask 077
  mkdir private
  mkdir private/credentials private/state
  head -c 32 /dev/urandom > private/credentials/master.key
  openssl rand -hex 32 > private/credentials/initial.token
  printf 'ARCHIVE_UID=%s\nARCHIVE_GID=%s\n' "$(id -u)" "$(id -g)" > .env
)
docker load -i docker-image.tar
docker compose up -d --no-build
```

访问 `http://127.0.0.1:9812`，在登录页输入 `private/credentials/initial.token` 中的令牌。首次成功后将令牌保存至凭据管理器，可移走初始令牌文件。后续启动使用数据目录里的加密令牌。主密钥须保留并在数据目录外单独备份。遗失主密钥将无法恢复原凭据。

默认仅向主机回环地址发布端口。跨主机使用时，先在前端配置 HTTPS 反向代理，保留认证头，允许长轮询和所需的上传大小、超时。为采集端填写其实际可达的 HTTPS 地址。不要将服务的明文 HTTP 端口直接暴露到公网。

## Windows 采集端模板

如需生成或升级采集端，将可信的同版 Windows x64 未绑定工作台复制为 `private/WeComArchive.exe`，核对文件版本和发布方提供的 SHA-256。将下列配置加入 `.env`，替换摘要后重新启动。

```ini
ARCHIVE_TEMPLATE_VERSION=0.0.24
ARCHIVE_TEMPLATE_SHA256=替换为64位小写十六进制摘要
```

```sh
docker compose -f compose.yaml -f compose.collector.yaml up -d --no-build
```

模板只读挂载。生成的 EXE 含设备凭据，仅分发给对应设备。没有模板时仍可管理和导入归档。后续使用模板时沿用这两个 Compose 文件。

## 在线升级

Docker 默认启用升级管理程序。原生部署按下文使用 `manage.py` 启动。进入“设置 → 关于”点击“检查更新”。检查会访问项目的 GitHub Release，仅显示更新的正式版本。启用超管模式后，点击“确认升级到指定版本并重启”。检查结果有效期为 15 分钟。

升级程序通过 HTTPS 下载已确认的 Linux 包，按发布源的 SHA-256 和大小核对文件。有采集端模板时还会下载并校验同版本的 Windows 工作台。已绑定设备保留原配置，设备上的程序仍由管理员另行发起升级。

下载校验通过后暂停接收新请求，等待已接收的任务完成，创建并校验完整备份，再启动新版。此时网页可能短暂断开，请等待页面重新连接。健康检查通过后才接收业务请求。备份失败时继续使用原版，新版启动失败或试运行中断时从升级前的备份恢复原版及原绑定。恢复失败时保留备份并停止服务，请检查磁盘空间、目录权限和主密钥。

默认将升级文件、当前版本记录和升级前备份存放在 `private/state/.serverData-updates/`，与数据目录同级。请预留完整备份和恢复所需的空间，限制目录权限，不要删除当前版本文件。保留主密钥和原部署文件。数据卷需允许服务用户执行程序，升级目录不可与其他实例共用。升级只切换服务端应用和已配置模板，保留基础镜像、启动程序和 Compose 配置。更新基础镜像或启动程序时请在停服备份后手动部署新版完整包。不要授予容器 Docker 控制权限。

## 停服维护

在同一目录执行，按实际路径替换示例中的备份目录。备份包含归档、附件、导出、已生成采集端及凭据密文，需限制访问。另行保留本版本程序和主密钥。

```sh
docker compose stop
docker compose run --rm --no-deps server backup /state
ls -d private/state/WeComArchive-backup-*
docker compose run --rm --no-deps server verify /state/WeComArchive-backup-实际目录名后缀
```

只做备份时可直接启动原服务。需要恢复时先执行以下命令，恢复会创建新目录。核对后将 `.env` 中的 `ARCHIVE_DATA` 设为 `/state/WeComArchive-restored-实际目录名后缀/serverData`，再执行确认和启动命令。

```sh
docker compose run --rm --no-deps server restore /state/WeComArchive-backup-实际目录名后缀 /state
ls -d private/state/WeComArchive-restored-*
```

```sh
docker compose run --rm --no-deps server activate
docker compose up -d --no-build
```

恢复确认会停用原设备、暂停计划并重置上传地址。检查后按需重新配置。当前支持同版 Linux 备份。Windows DPAPI 凭据目录不能直接挂载到 Linux。迁移归档内容可用 Windows 导出的完整 JSON，设备须另行绑定。

## 直接运行和源码构建

程序使用 glibc 和 OpenSSL 3，在 Debian 12 环境验证。原生部署请使用普通用户和 Python 3.11 或更高版本。将 `WECOM_ARCHIVE_SERVER_DATA` 设为独立数据目录绝对路径（0700），`WECOM_ARCHIVE_MASTER_KEY_FILE` 和首次启动的 `WECOM_ARCHIVE_INITIAL_TOKEN_FILE` 指向该目录外权限为 0600 的独立文件。数据目录的父目录须允许该用户创建升级目录。修改监听地址使用 `WECOM_ARCHIVE_SERVER_LISTEN`，非回环地址另需 `WECOM_ARCHIVE_SERVER_ALLOW_REMOTE=true`。模板环境变量见 `compose.collector.yaml`。

使用上文首次启动步骤创建凭据和目录后，可以跳过 Docker 命令，执行以下命令。已部署过的实例沿用原有目录和主密钥。

```sh
export WECOM_ARCHIVE_SERVER_DATA="$PWD/private/state/serverData"
export WECOM_ARCHIVE_MASTER_KEY_FILE="$PWD/private/credentials/master.key"
export WECOM_ARCHIVE_INITIAL_TOKEN_FILE="$PWD/private/credentials/initial.token"
python3 -I -B manage.py serve
```

使用 systemd 时也应启动此管理程序。维护时使用 `python3 -I -B manage.py` 加相同子命令以调用当前安装版本。直接执行 `./wecom-archive-server serve` 仅运行包内基础版本，不提供在线升级。恢复到新目录前请确认部署包与备份版本一致。

从源码构建时，在已准备前端依赖、Rust 1.98.1、C 工具链和 OpenSSL 3 开发库的 Linux x86-64 环境中，从仓库根目录执行。使用源码构建的镜像时跳过上面的 `docker load`。

```sh
pnpm build:server
cargo build --locked --release -p wecom-archive-server --bin wecom-archive-server
install -m 0555 target/release/wecom-archive-server deploy/linux/
cd deploy/linux
docker compose build
```
