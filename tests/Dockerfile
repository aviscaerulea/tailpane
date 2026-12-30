# 画面テスト用のサーバー
# 色付きの行、標準エラー、上書きする行を出して待ち続け、SIGTERM を受けると「stopped」を出して終わる。
FROM busybox:1.37-musl
CMD ["sh", "-c", "trap 'echo stopped; exit 0' TERM; printf '\\033[32mINFO\\033[0m start\\n'; echo warning >&2; printf 'load 50%%\\rload 100%%\\n'; echo ready; while :; do sleep 1 & wait $!; done"]
