#!/usr/bin/env bash
export DEVECO_HOME="${DEVECO_HOME:-/Applications/DevEco-Studio.app/Contents}"
export DEVECO_SDK_HOME="${DEVECO_SDK_HOME:-$DEVECO_HOME/sdk}"
export OHOS_NDK_HOME="${OHOS_NDK_HOME:-$DEVECO_SDK_HOME/default/openharmony/native}"
export JAVA_HOME="$DEVECO_HOME/jbr/Contents/Home"
export PATH="$DEVECO_HOME/tools/ohpm/bin:$DEVECO_HOME/tools/hvigor/bin:$DEVECO_HOME/tools/node/bin:$JAVA_HOME/bin:$PATH"

ohos_target=aarch64-unknown-linux-ohos
ohos_llvm="$OHOS_NDK_HOME/llvm/bin"
export CC_aarch64_unknown_linux_ohos="$ohos_llvm/$ohos_target-clang"
export CXX_aarch64_unknown_linux_ohos="$ohos_llvm/$ohos_target-clang++"
export CXXSTDLIB_aarch64_unknown_linux_ohos=c++_shared
export AR_aarch64_unknown_linux_ohos="$ohos_llvm/llvm-ar"
export RANLIB_aarch64_unknown_linux_ohos="$ohos_llvm/llvm-ranlib"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER="$CC_aarch64_unknown_linux_ohos"
export CMAKE_TOOLCHAIN_FILE_aarch64_unknown_linux_ohos="$OHOS_NDK_HOME/build/cmake/ohos.toolchain.cmake"
