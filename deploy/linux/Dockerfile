FROM rust:1.98.1-bookworm AS libraries
RUN mkdir -p /runtime/usr/share/doc /runtime/usr/lib/x86_64-linux-gnu /runtime/usr/bin /runtime/etc/ssl/certs && \
    cp /usr/bin/python3.11 /runtime/usr/bin/ && \
    cp -a /usr/lib/python3.11 /runtime/usr/lib/ && \
    cp /usr/lib/x86_64-linux-gnu/libexpat.so.1 /runtime/usr/lib/x86_64-linux-gnu/ && \
    cp /etc/ssl/certs/ca-certificates.crt /runtime/etc/ssl/certs/ && \
    for name in python3.11-minimal libpython3.11-minimal libpython3.11-stdlib libexpat1 ca-certificates; do \
      mkdir -p /runtime/usr/share/doc/$name && cp /usr/share/doc/$name/copyright /runtime/usr/share/doc/$name/ || exit 1; \
    done
FROM debian:bookworm-slim
COPY --from=libraries /runtime/ /
COPY --from=libraries /usr/lib/x86_64-linux-gnu/libssl.so.3 /usr/lib/x86_64-linux-gnu/libcrypto.so.3 /usr/lib/x86_64-linux-gnu/
COPY --from=libraries /usr/share/doc/libssl3/copyright /usr/share/doc/libssl3/copyright
COPY --chmod=0555 wecom-archive-server /usr/local/bin/wecom-archive-server
COPY --chmod=0444 manage.py /usr/local/bin/manage.py
USER 10001:10001
ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt \
    WECOM_ARCHIVE_SERVER_DATA=/state/serverData \
    WECOM_ARCHIVE_MASTER_KEY_FILE=/credentials/master.key \
    WECOM_ARCHIVE_INITIAL_TOKEN_FILE=/credentials/initial.token
ENTRYPOINT ["/usr/bin/python3.11", "-I", "-B", "/usr/local/bin/manage.py"]
CMD ["serve"]
