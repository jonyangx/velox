package org.velox.client;

/**
 * 客户端构建器（API 形态映射冻结口径：{@code VeloxClient.builder()…build()} 直接产出客户端）。
 * 设置项委托 {@link VeloxSettings.Builder}；build() 先全量校验设置再构造客户端。
 */
public final class VeloxClientBuilder {

  private final VeloxSettings.Builder settings = VeloxSettings.builder();

  public VeloxClientBuilder registryEndpoint(String v) {
    settings.registryEndpoint(v);
    return this;
  }

  public VeloxClientBuilder configEndpoint(String v) {
    settings.configEndpoint(v);
    return this;
  }

  public VeloxClientBuilder meshEndpoint(String v) {
    settings.meshEndpoint(v);
    return this;
  }

  public VeloxClientBuilder heartbeatTtlSecs(long v) {
    settings.heartbeatTtlSecs(v);
    return this;
  }

  public VeloxClientBuilder heartbeatIntervalSecs(long v) {
    settings.heartbeatIntervalSecs(v);
    return this;
  }

  public VeloxClientBuilder requestTimeoutMs(long v) {
    settings.requestTimeoutMs(v);
    return this;
  }

  public VeloxClientBuilder watchTimeoutSecs(long v) {
    settings.watchTimeoutSecs(v);
    return this;
  }

  public VeloxClientBuilder watchRequestMarginMs(long v) {
    settings.watchRequestMarginMs(v);
    return this;
  }

  public VeloxClientBuilder retryRead(RetryPolicy v) {
    settings.retryRead(v);
    return this;
  }

  public VeloxClientBuilder retryWrite(RetryPolicy v) {
    settings.retryWrite(v);
    return this;
  }

  public VeloxClientBuilder retryMesh(RetryPolicy v) {
    settings.retryMesh(v);
    return this;
  }

  public VeloxClientBuilder snapshotCache(VeloxSettings.SnapshotCacheSetting v) {
    settings.snapshotCache(v);
    return this;
  }

  public VeloxClientBuilder configPollIntervalMs(long v) {
    settings.configPollIntervalMs(v);
    return this;
  }

  /** 追加一条默认 header（按序生效）。 */
  public VeloxClientBuilder defaultHeader(String name, String value) {
    settings.defaultHeader(name, value);
    return this;
  }

  /** 构建（设置全量校验 + 客户端构造）。 */
  public VeloxClient build() {
    return VeloxClient.ofSettings(settings.build());
  }
}
