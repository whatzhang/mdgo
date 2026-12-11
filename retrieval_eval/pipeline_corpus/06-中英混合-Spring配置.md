# Spring Boot 配置实践 Notes

## application.yml 关键项

```yaml
spring:
  datasource:
    url: jdbc:mysql://localhost:3306/demo
    username: root
  jpa:
    hibernate:
      ddl-auto: validate
```

## 常见的连接池参数

连接池的核心参数包括 maximumPoolSize、minimumIdle、connectionTimeout 与 idleTimeout。maximumPoolSize 过小会导致请求排队，过大则可能压垮数据库。

## Cache 与 Redis

使用 Redis 做缓存时，需要区分缓存击穿（hot key 失效）、缓存穿透（查询不存在的数据）与缓存雪崩（大量 key 同时失效）。三者的处理方式不同：击穿用互斥锁或逻辑过期，穿透用布隆过滤器或空值缓存，雪崩用过期时间加随机抖动。

## 排查清单

1. 确认 datasource URL 与驱动版本匹配
2. 确认连接池与数据库最大连接数匹配
3. 确认 Redis 序列化方式一致
4. 观察慢查询日志与 GC 日志

## Troubleshooting

If the application fails to start, check `spring.profiles.active` and whether the configuration file is under `src/main/resources`. A common mistake is mixing YAML indentation with tabs.
