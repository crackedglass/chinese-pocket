FROM node:24-bookworm-slim AS frontend
WORKDIR /build
COPY frontend/package*.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

FROM rust:bookworm AS backend
WORKDIR /build
COPY backend/Cargo.toml backend/Cargo.lock ./
COPY backend/src ./src
RUN cargo build --locked --release

FROM debian:bookworm-slim AS whisper
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates cmake g++ git make \
    && rm -rf /var/lib/apt/lists/*
RUN git clone --depth 1 --branch v1.8.2 https://github.com/ggml-org/whisper.cpp.git /src \
    && cmake -S /src -B /build -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF \
        -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF -DWHISPER_BUILD_TESTS=OFF \
    && cmake --build /build --target whisper-cli --parallel 2

FROM debian:bookworm-slim
WORKDIR /opt/chinese-pocket
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates ffmpeg libstdc++6 tesseract-ocr tesseract-ocr-chi-sim tesseract-ocr-eng tesseract-ocr-rus \
    && rm -rf /var/lib/apt/lists/*
COPY --from=backend /build/target/release/chinese-pocket /usr/local/bin/
COPY --from=whisper /build/bin/whisper-cli /usr/local/bin/
COPY --from=frontend /build/dist /opt/chinese-pocket/frontend/dist
ENV BOT_DB_PATH=/data/vocabulary.sqlite3
EXPOSE 8000
ENTRYPOINT ["chinese-pocket"]
CMD ["web"]
