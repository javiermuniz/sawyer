ARG BASE
FROM ${BASE}
COPY python /opt/grader-python
COPY wheels /opt/grader-wheels
COPY bin /root/.local/bin
RUN /bin/bash -c 'source /root/.local/bin/env && uvx -p 3.13 -w pytest==8.4.1 -w pytest-json-ctrf==0.3.5 pytest --version'
