FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends python3 wireguard-tools iproute2 qrencode socat && rm -rf /var/lib/apt/lists/*
COPY service.py /opt/service.py
CMD ["python3","-u","/opt/service.py"]
