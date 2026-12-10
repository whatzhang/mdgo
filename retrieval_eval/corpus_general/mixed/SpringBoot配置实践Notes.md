---
title: Spring Boot Configuration Notes
tags:
  - SpringBoot
  - 配置
  - 中英混合
---

# Spring Boot 配置实践 Notes

## 项目背景

这个 project 主要做 user management service，
用 Spring Boot 3.2 + Java 17，数据库是 PostgreSQL。

## 配置文件分层

Spring Boot 支持多层 config：`application.yml` 是基础配置，
`application-dev.yml` 和 `application-prod.yml` 分别覆盖环境差异。

关键点是 **profile 激活机制**，可以用命令行参数
`--spring.profiles.active=dev`，也可以用环境变量 `SPRING_PROFILES_ACTIVE`。

## 常见坑

1. **配置优先级**容易搞混：命令行参数 > 环境变量 > `application-{profile}.yml` > `application.yml`
2. 中文注释在 YAML 里没问题，但**缩进必须用空格**，不能用 Tab
3. `@Value` 注解读不到配置时不会报错，只会注入空字符串，排查起来很隐蔽

## 代码示例

```java
@ConfigurationProperties(prefix = "app.search")
public class SearchProperties {
    private String embeddingModel = "bge-small-zh";
    private int topK = 20;
    // getter / setter
}
```

## 总结

配置管理的核心是**单一职责**：每个环境的差异只放在自己的 profile 文件里，
公共配置不要散落各处。团队协作时建议用 config server 或 Git 管理。
