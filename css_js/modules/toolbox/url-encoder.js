/**
 * 工具箱 · URL 编解码（从 main.html 拆出）
 */
(function () {
    'use strict';

        async function openUrlEncoderFile() {
            await switchToView(contentMain);
            renderUrlEncoderFile();
        }
        function renderUrlEncoderFile() {
            contentMain.innerHTML = `
                    <div class="urlEncoder-container">
                        <div class="urlEncoder-card">
                            <div class="urlEncoder-card-title">原始内容</div>
                            <textarea id="encoder-input" class="urlEncoder-textarea" placeholder="请输入需要编码或解码的内容..."></textarea>
                            <div class="urlEncoder-tip">支持中文、特殊字符、参数串自动处理</div>
                        </div>
                        <div class="urlEncoder-btn-group">
                            <button class="btn btn-primary btn-lg" onclick="doEncodeUrl()">encodeURI编码</button>
                            <button class="btn btn-primary btn-lg" onclick="doDecodeUrl()">decodeURI解码</button>
                            <button class="btn btn-secondary btn-lg" onclick="doSwapEncodeDecode()">内容交换</button>
                            <button class="btn btn-secondary btn-lg" onclick="clearEncoderValue()">清空输入</button>
                            <button class="btn btn-secondary btn-lg" onclick="clearEncoderResult()">清空结果</button>
                            <button class="btn btn-secondary btn-lg" onclick="copyEncoderResult()">复制结果</button>
                            <button class="btn btn-success btn-lg" onclick="doEncodeURIComponent()">encodeURIComponent编码</button>
                            <button class="btn btn-success btn-lg" onclick="doDecodeURIComponent()">decodeURIComponent解码</button>
                        </div>
                        <div class="urlEncoder-card">
                            <div class="urlEncoder-card-title">转换结果</div>
                            <textarea id="encoder-result" class="urlEncoder-textarea" readonly placeholder="转换后内容将显示在这里..."></textarea>
                        </div>
                        <div class="urlEncoder-footer">
                            <p>encodeURI 保留 <code>A-Z a-z 0-9 ; , / ? : @ & = + $ - _ . ! ~ * ' ( ) #</code></p>
                            <p>encodeURIComponent 额外编码 <code>/ ? : @ & = + $ , ; #</code>，适合作为 URL 参数值</p>
                        </div>
                    </div>`;
        }
        function doEncodeUrl() {
            const input = document.getElementById('encoder-input').value;
            const result = document.getElementById('encoder-result');
            result.value = encodeURI(input);
        }
        function doDecodeUrl() {
            const input = document.getElementById('encoder-input').value;
            const result = document.getElementById('encoder-result');
            result.value = decodeURI(input);
        }
        function doEncodeURIComponent() {
            const input = document.getElementById('encoder-input').value;
            const result = document.getElementById('encoder-result');
            result.value = encodeURIComponent(input);
        }
        function doDecodeURIComponent() {
            const input = document.getElementById('encoder-input').value;
            const result = document.getElementById('encoder-result');
            result.value = decodeURIComponent(input);
        }
        function doSwapEncodeDecode() {
            const input = document.getElementById('encoder-input');
            const result = document.getElementById('encoder-result');
            const temp = result.value;
            result.value = input.value;
            input.value = temp;
        }
        function clearEncoderValue() {
            document.getElementById('encoder-input').value = '';
        }
        function clearEncoderResult() {
            document.getElementById('encoder-result').value = '';
        }
        async function copyEncoderResult() {
            const result = document.getElementById('encoder-result');
            if (result.value) {
                await copyTextToClipboard(result.value);
                showNotification('✓ 复制成功', 'success');
            } else {
                showNotification('✗ 结结果为空', 'error');
            }
        }

    // 兼容旧内联 onclick 逻辑（renderUrlEncoderFile 生成的是全局函数名）
    window.doEncodeUrl = doEncodeUrl;
    window.doDecodeUrl = doDecodeUrl;
    window.doEncodeURIComponent = doEncodeURIComponent;
    window.doDecodeURIComponent = doDecodeURIComponent;
    window.doSwapEncodeDecode = doSwapEncodeDecode;
    window.clearEncoderValue = clearEncoderValue;
    window.clearEncoderResult = clearEncoderResult;
    window.copyEncoderResult = copyEncoderResult;

    window.MdToolbox = window.MdToolbox || {};
    window.MdToolbox.urlEncoder = { open: openUrlEncoderFile };
})();
