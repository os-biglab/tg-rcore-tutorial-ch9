#!/bin/bash
# ch9 测试脚本

set -e

GREEN='\033[0;32m'
RED='\033[0;31m'
YELLOW='\033[0;33m'
NC='\033[0m'

CHECKER_MANIFEST="../tg-rcore-tutorial-checker/Cargo.toml"
HOST_TARGET="$(rustc -vV | sed -n 's/^host: //p')"
set -o pipefail

run_base() {
    echo "运行 ch9 基础测试..."
    cargo clean
    export CHAPTER=-9
    echo -e "${YELLOW}────────── cargo run 输出 ──────────${NC}"
    if cargo run 2>&1 | tee /dev/stderr | cargo run --target "$HOST_TARGET" --manifest-path "$CHECKER_MANIFEST" -- --ch 9; then
        echo ""
        echo -e "${YELLOW}────────── 测试结果 ──────────${NC}"
        echo -e "${GREEN}✓ ch9 基础测试通过${NC}"
        cargo clean
        return 0
    else
        echo ""
        echo -e "${YELLOW}────────── 测试结果 ──────────${NC}"
        echo -e "${RED}✗ ch9 基础测试失败${NC}"
        cargo clean
        return 1
    fi
}

run_exercise() {
    echo "运行 ch9 练习测试..."
    cargo clean
    export CHAPTER=9
    echo -e "${YELLOW}────────── cargo run --features exercise 输出 ──────────${NC}"
    if cargo run --features exercise 2>&1 | tee /dev/stderr | cargo run --target "$HOST_TARGET" --manifest-path "$CHECKER_MANIFEST" -- --ch 9 --exercise; then
        echo ""
        echo -e "${YELLOW}────────── 测试结果 ──────────${NC}"
        echo -e "${GREEN}✓ ch9 练习测试通过${NC}"
        cargo clean
        return 0
    else
        echo ""
        echo -e "${YELLOW}────────── 测试结果 ──────────${NC}"
        echo -e "${RED}✗ ch9 练习测试失败${NC}"
        cargo clean
        return 1
    fi
}

case "${1:-all}" in
    base)
        run_base
        ;;
    exercise)
        run_exercise
        ;;
    all)
        run_base
        echo ""
        run_exercise
        ;;
    *)
        echo "用法: $0 [base|exercise|all]"
        exit 1
        ;;
esac
