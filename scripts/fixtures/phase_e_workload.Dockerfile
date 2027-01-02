FROM alpine:3.18
ARG HEAVY_BUILD=1
ARG BUILD_HOLD_SECONDS=0
ARG ACCEPTANCE_RUN=shared-fixture
LABEL masterdeploy.acceptance.run=${ACCEPTANCE_RUN}
ENV PORT=8080
RUN if [ "$HEAVY_BUILD" = 1 ]; then \
      dd if=/dev/zero of=/build-payload bs=1M count=128 && \
      for pass in $(seq 1 32); do sha256sum /build-payload >/dev/null || exit 1; done && \
      rm /build-payload; \
    fi
RUN apk add --no-cache busybox-extras && echo release-fixture >/index.html && sleep "$BUILD_HOLD_SECONDS"
CMD ["sh","-c","exec busybox-extras httpd -f -p \"$PORT\" -h /"]
