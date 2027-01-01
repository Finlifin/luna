# Portable Ubuntu 22.04 (glibc 2.35) build image for Flurry's LLVM 23 + ld.lld
# Produces a lean, relocatable /opt/llvm-23 containing libLLVM.so.23 and ld.lld
# with zero libedit, libxml2, icu, terminfo, libffi, or libzstd dependencies.
FROM ubuntu:22.04

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    clang \
    cmake \
    curl \
    git \
    lld \
    ninja-build \
    patchelf \
    python3 \
    xz-utils \
    zstd \
    && rm -rf /var/lib/apt/lists/*

ARG LLVM_VERSION=23.1.5
ARG BUILD_JOBS=24
ARG LINK_JOBS=4

WORKDIR /build

RUN set -eux; \
    TARBALL="llvm-project-${LLVM_VERSION}.src.tar.xz"; \
    URL="https://github.com/llvm/llvm-project/releases/download/llvmorg-${LLVM_VERSION}/${TARBALL}"; \
    if curl -fsSL --retry 3 "$URL" -o "$TARBALL"; then \
        tar -xf "$TARBALL"; \
        mv "llvm-project-${LLVM_VERSION}.src" llvm-project; \
        rm -f "$TARBALL"; \
    else \
        git clone --depth 1 --branch "llvmorg-${LLVM_VERSION}" \
            https://github.com/llvm/llvm-project.git llvm-project; \
    fi

RUN cmake -S /build/llvm-project/llvm -B /build/llvm-build -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX=/opt/llvm-23 \
    -DCMAKE_C_COMPILER=clang \
    -DCMAKE_CXX_COMPILER=clang++ \
    -DLLVM_USE_LINKER=lld \
    -DLLVM_ENABLE_PROJECTS="lld" \
    -DLLVM_TARGETS_TO_BUILD="X86;AArch64;WebAssembly" \
    -DLLVM_BUILD_LLVM_DYLIB=ON \
    -DLLVM_LINK_LLVM_DYLIB=ON \
    -DLLVM_BUILD_TOOLS=OFF \
    -DLLVM_INCLUDE_BENCHMARKS=OFF \
    -DLLVM_INCLUDE_EXAMPLES=OFF \
    -DLLVM_INCLUDE_TESTS=OFF \
    -DLLVM_INCLUDE_UTILS=OFF \
    -DLLVM_INCLUDE_DOCS=OFF \
    -DLLVM_ENABLE_BINDINGS=OFF \
    -DLLVM_ENABLE_FFI=OFF \
    -DLLVM_ENABLE_LIBEDIT=OFF \
    -DLLVM_ENABLE_LIBXML2=OFF \
    -DLLVM_ENABLE_TERMINFO=OFF \
    -DLLVM_ENABLE_Z3_SOLVER=OFF \
    -DLLVM_ENABLE_ZLIB=OFF \
    -DLLVM_ENABLE_ZSTD=OFF \
    -DLLVM_PARALLEL_LINK_JOBS=${LINK_JOBS} \
    && ninja -C /build/llvm-build -j ${BUILD_JOBS} LLVM lld opt \
    && mkdir -p /opt/llvm-23/bin /opt/llvm-23/lib \
    && cp -a /build/llvm-build/bin/lld /opt/llvm-23/bin/lld \
    && cp -a /build/llvm-build/bin/opt /opt/llvm-23/bin/opt \
    && ln -sf lld /opt/llvm-23/bin/ld.lld \
    && cp -a /build/llvm-build/lib/libLLVM*.so* /opt/llvm-23/lib/ \
    && (cp -a /build/llvm-build/lib/liblld*.so* /opt/llvm-23/lib/ 2>/dev/null || true) \
    && strip --strip-unneeded /opt/llvm-23/lib/libLLVM*.so* /opt/llvm-23/bin/lld /opt/llvm-23/bin/opt \
    && rm -rf /build/llvm-build /build/llvm-project

ENV PATH="/opt/llvm-23/bin:${PATH}"
ENV LD_LIBRARY_PATH="/opt/llvm-23/lib"

RUN echo "=== ldd /opt/llvm-23/lib/libLLVM.so.* ===" \
    && ldd /opt/llvm-23/lib/libLLVM*.so* \
    && echo "=== ldd /opt/llvm-23/bin/ld.lld ===" \
    && ldd /opt/llvm-23/bin/ld.lld \
    && /opt/llvm-23/bin/ld.lld --version
