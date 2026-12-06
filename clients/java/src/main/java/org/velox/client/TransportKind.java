package org.velox.client;

/** 传输层故障类别（语义规格 §2.1）。 */
public enum TransportKind {
  CONNECTION_REFUSED("connection refused"),
  TIMEOUT("timeout"),
  DNS_FAILURE("dns failure"),
  OTHER("transport error");

  private final String display;

  TransportKind(String display) {
    this.display = display;
  }

  @Override
  public String toString() {
    return display;
  }
}
