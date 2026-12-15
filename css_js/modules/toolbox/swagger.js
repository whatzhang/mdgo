/**
 * 工具箱 · Swagger Editor（从 main.html 拆出）
 */
(function () {
    'use strict';

    let swaggerEditor = null;

        async function isSwaggerFile(file) {
            const parts = file.name.split(DOT);
            const ext = parts.length > 1 ? parts.pop().toLowerCase() : '';
            if (!['yaml', 'yml', 'json'].includes(ext)) return false;
            const bytesToRead = 8 * 1024;
            const slice = file.slice(0, bytesToRead);
            const text = await slice.text();
            const first20Lines = text.split('\n').slice(0, 20).join('\n');
            return /"openapi"\s*:|openapi:\s*["\d.]+/i.test(first20Lines) || /"swagger"\s*:\s*"[^"]*2\./i.test(first20Lines);
        }

        function swaggerEditorAdd(text) {
            // 保存/恢复全局 define，避免 Monaco AMD Loader 的 define 干扰 Swagger Editor 的 UMD 模块
            const savedDefine = window.define;
            try {
                window.define = undefined;
                return SwaggerEditorBundle({
                    dom_id: '#swagger-editor-container',
                    presets: [SwaggerEditorStandalonePreset],
                    layout: 'StandaloneLayout',
                    defaultModelRendering: 'model',
                    showExtensions: true,
                    showCommonExtensions: true,
                    tryItOutEnabled: true,
                    spec: text,
                    deepLinking: true,
                    docExpansion: 'list',
                    defaultModelsExpandDepth: 2,
                    defaultModelExpandDepth: 2
                });
            } finally {
                window.define = savedDefine;
            }
        }

        async function renderSwaggerFile(text, fileName) {
            await switchToView(swaggerEditorContainer);
            const capturedFileName = fileName;
            const capturedFileHandle = currentFileHandle;
            let capturedOriginalContent = text;

            _initSwaggerEditor(text);

            async function handleSwaggerSave(e) {
                const isMod = e.metaKey || e.ctrlKey;
                if (e.key === 's' && isMod && !e.shiftKey && !e.altKey) {
                    e.preventDefault();
                    if (currentFileName !== capturedFileName) return;
                    try {
                        const currentSpec = _getSwaggerSpec();
                        if (currentSpec && currentSpec !== capturedOriginalContent) {
                            const saved = await saveExistFileContent(currentSpec, true, capturedFileHandle);
                            capturedOriginalContent = currentSpec;
                            if (saved && typeof recordFileSaveOperation === 'function') {
                                recordFileSaveOperation(capturedFileHandle, '', true);
                            }
                        } else {
                            showNotification('内容无变化', 'warning');
                        }
                    } catch (err) {
                        console.error('swagger 内容保存失败', err);
                        showNotification('✗ 保存失败: ' + err.message, 'error');
                    }
                }
            }
            if (window._swaggerSaveHandler) {
                window.removeEventListener('keydown', window._swaggerSaveHandler, true);
            }
            window.addEventListener('keydown', handleSwaggerSave, true);
            window._swaggerSaveHandler = handleSwaggerSave;
        }

        /** 初始化或更新 Swagger Editor（单例模式，用 updateSpec 更新内容避免 Worker 重建） */
        function _initSwaggerEditor(spec) {
            if (!swaggerEditor) {
                swaggerEditor = swaggerEditorAdd(spec);
            }
            swaggerEditor.specActions.updateSpec(spec);
        }

        /** 从 Swagger Editor 的 ACE 编辑器中获取当前内容（公共方法） */
        function _getSwaggerSpec() {
            const aceEl = swaggerEditorContainer.querySelector('.ace_editor');
            return (aceEl && window.ace) ? ace.edit(aceEl).getValue() : '';
        }

        async function openSwaggerDemo() {
            await switchToView(swaggerEditorContainer);
            _initSwaggerEditor(`openapi: "3.0.0"
info:
  title: 示例 API 文档
  description: 这是一个 Swagger 示例，包含常用的 HTTP 方法
  version: "1.0.0"
servers:
  - url: http://127.0.0.1:8091
    description: 测试环境
tags:
  - name: 系统
  - name: 用户
paths:
  /api/system/health:
    get:
      tags:
        - 系统
      summary: 健康检查
      responses:
        '200':
          description: 系统健康
          content:
            application/json:
              schema:
                \$ref: '#/components/schemas/CheckResult'
        '500': 
          description: 系统宕机
  /users:
    get:
      tags:
        - 用户
      summary: 获取用户列表
      description: 返回所有用户的列表，支持分页
      parameters:
        - name: page
          in: query
          description: 页码
          required: false
          schema:
            type: integer
            default: 1
        - name: limit
          in: query
          description: 每页数量
          required: false
          schema:
            type: integer
            default: 20
      responses:
        '200':
          description: 成功返回用户列表
          content:
            application/json:
              schema:
                type: array
                items:
                  \$ref: '#/components/schemas/User'
    post:
      tags:
        - 用户
      summary: 创建新用户
      description: 创建一个新的用户账户
      requestBody:
        required: true
        content:
          application/json:
            schema:
              \$ref: '#/components/schemas/CreateUserRequest'
      responses:
        '201':
          description: 用户创建成功
          content:
            application/json:
              schema:
                \$ref: '#/components/schemas/User'
        '400':
          description: 请求参数错误
  /users/{userId}:
    put:
      tags:
        - 用户
      summary: 更新用户信息
      description: 更新指定用户的全部信息
      parameters:
        - name: userId
          in: path
          description: 用户 ID
          required: true
          schema:
            type: integer
      requestBody:
        required: true
        content:
          application/json:
            schema:
              \$ref: '#/components/schemas/CreateUserRequest'
      responses:
        '200':
          description: 用户信息更新成功
          content:
            application/json:
              schema:
                \$ref: '#/components/schemas/User'
        '404':
          description: 用户不存在
    delete:
      tags:
        - 用户
      summary: 删除用户
      description: 根据用户 ID 删除指定用户
      parameters:
        - name: userId
          in: path
          description: 用户 ID
          required: true
          schema:
            type: integer
      responses:
        '204':
          description: 用户删除成功（无返回内容）
        '404':
          description: 用户不存在
components:
  schemas:
    User:
      type: object
      properties:
        id:
          type: integer
          description: 用户 ID
        name:
          type: string
          description: 用户名
        email:
          type: string
          format: email
          description: 邮箱
        createdAt:
          type: string
          format: date-time
          description: 创建时间
    CreateUserRequest:
      type: object
      required:
        - name
        - email
      properties:
        name:
          type: string
          description: 用户名
        email:
          type: string
          format: email
          description: 邮箱
    CheckResult:
      type: object
      properties:
        success:
          type: boolean
        message:
          type: string
        code:
          type: integer          
`);
            setControlsState({ topControls: false, newFileControls: false, editBtn: false, previewBtn: false, saveBtn: false });

            async function handleSwaggerDemoSave(e) {
                const isMod = e.metaKey || e.ctrlKey;
                if (e.key === 's' && isMod && !e.shiftKey && !e.altKey) {
                    e.preventDefault();
                    try {
                        const currentSpec = _getSwaggerSpec();
                        if (!currentSpec) return;
                        await showSaveModal({
                            title: '保存 Swagger 文件',
                            getDefaultFileName: () => 'api.yaml',
                            getContent: () => currentSpec,
                            onSave: doSaveToFolder
                        });
                    } catch (err) {
                        console.error('swagger 内容保存失败', err);
                        showNotification('✗ 保存失败: ' + err.message, 'error');
                    }
                }
            }
            if (window._swaggerDemoSaveHandler) {
                window.removeEventListener('keydown', window._swaggerDemoSaveHandler, true);
            }
            window.addEventListener('keydown', handleSwaggerDemoSave, true);
            window._swaggerDemoSaveHandler = handleSwaggerDemoSave;
        }

        async function destroySwaggerEditor() {
            if (window._swaggerSaveHandler) {
                window.removeEventListener('keydown', window._swaggerSaveHandler, true);
                window._swaggerSaveHandler = null;
            }
            if (window._swaggerDemoSaveHandler) {
                window.removeEventListener('keydown', window._swaggerDemoSaveHandler, true);
                window._swaggerDemoSaveHandler = null;
            }
        }

    window.MdToolbox = window.MdToolbox || {};
    window.MdToolbox.swagger = {
        open: openSwaggerDemo,
        isSwaggerFile: isSwaggerFile,
        renderFile: renderSwaggerFile,
        destroy: destroySwaggerEditor
    };
})();
