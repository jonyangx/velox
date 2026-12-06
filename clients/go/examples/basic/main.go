// go run examples/basic/main.go
// 最小可运行示例（FR-12）：注册 → 观察 ≥1 心跳 → 经 mesh 调用 → graceful 注销。
package main

import (
	"context"
	"fmt"
	"time"

	velox "github.com/velox-project/velox-client-go/veloxclient"
)

func main() {
	client, err := velox.NewClient(
		velox.WithRegistryEndpoint("http://127.0.0.1:8300"), // 或环境变量 VELOX_CLIENT__REGISTRY_ENDPOINT
		velox.WithMeshEndpoint("http://127.0.0.1:8100"),
	)
	if err != nil {
		panic(err)
	}
	ctx := context.Background()

	// 注册（SDK 内置心跳任务，间隔默认 ttl/3 = 10s）
	handle, err := client.Register(ctx, velox.NewRegisterRequest("demo-consumer-go", "127.0.0.1", 9210).
		WithMetadata("lang", "go").WithMetadata("role", "example"))
	if err != nil {
		panic(err)
	}
	fmt.Printf("registered: id=%s (heartbeat ttl/3 默认 10s)\n", handle.ID())
	time.Sleep(11 * time.Second) // 观察 ≥1 心跳周期

	// 经 mesh 服务名调用（非 2xx 归结构化错误）
	resp, err := client.Invoke(ctx, velox.NewMeshGet("demo-provider", "greeting"))
	if err != nil {
		fmt.Printf("mesh invoke failed: %v\n", err)
	} else {
		fmt.Printf("mesh invoke: status=%d body=%s\n", resp.Status, resp.Text())
	}

	// graceful 注销 + 关停后台任务
	if _, err := client.Deregister(ctx, handle); err != nil {
		fmt.Printf("deregister failed: %v\n", err)
	}
	client.Close()
	fmt.Println("done")
}
