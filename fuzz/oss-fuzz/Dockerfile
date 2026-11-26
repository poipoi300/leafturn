# OSS-Fuzz build image for Leafturn, copied to projects/leafturn/ in
# google/oss-fuzz with project.yaml. The build script stays in this
# repository, so changing it needs no OSS-Fuzz pull request.
FROM gcr.io/oss-fuzz-base/base-builder-rust
RUN git clone --depth 1 https://github.com/poipoi300/leafturn leafturn
WORKDIR $SRC/leafturn
RUN cp fuzz/oss-fuzz/build.sh $SRC/build.sh
